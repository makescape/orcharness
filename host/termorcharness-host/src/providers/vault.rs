//! The machine's vault: the secrets of its instances (an API key), by reference, never
//! in `providers.json`, never sent back to a window (`docs/agents/provider-instances.md`,
//! « Secrets »).
//!
//! Two backends, and the vault says which one holds them ([`Vault::backend`]), never a
//! silent switch from one to the other:
//! - **macOS**: the login keychain, a generic password of service `termorcharness` whose account
//!   is the reference and the data directory it serves, set and read through the
//!   Security framework: the value never goes on a command line (`security
//!   add-generic-password -w` would show it to `ps`).
//! - **elsewhere** (Linux, Windows, and the tests): one file per secret in
//!   `<data>/secrets/`, a private folder (0700) of private files (0600) written whole
//!   through a temporary file renamed over it. **Not encrypted**: as safe as the user's
//!   account, which is what the screen must say of it.
//!
//! A value is never logged, never in `Debug`, never in an error: errors name the
//! reference only.
use serde::Serialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use termorcharness_core::engine_env::SecretValue;

/// The folder of the file backend, in the data directory.
pub const DIR: &str = "secrets";
const MAX_REFERENCE: usize = 128;
/// An API key is a few hundred bytes at most.
const MAX_VALUE: usize = 8 * 1024;

/// Where the vault keeps its secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Backend {
    /// The macOS login keychain.
    Keychain,
    /// Private files of the data directory, not encrypted.
    File,
}

/// The vault of the machine whose data directory is `data_dir`.
#[derive(Debug, Clone)]
pub struct Vault {
    data_dir: PathBuf,
    backend: Backend,
}

/// The reference of the secret variable `var` of the instance `instance`:
/// `provider-env-<instance>-<var in lowercase>`. Lowercase, so that two references
/// never name the same file on a case-insensitive disk.
pub fn reference_for(instance: &super::InstanceId, var: &str) -> Result<String, String> {
    let reference = format!(
        "provider-env-{}-{}",
        instance.as_str(),
        var.to_ascii_lowercase()
    );
    check_reference(&reference)?;
    Ok(reference)
}

/// A reference is an opaque id: lowercase ASCII letters, digits, `-` and `_`,
/// starting with a letter, 128 bytes at most. It becomes a file name or a keychain
/// account, and nothing else.
pub fn check_reference(reference: &str) -> Result<(), String> {
    let valid = !reference.is_empty()
        && reference.len() <= MAX_REFERENCE
        && reference.as_bytes()[0].is_ascii_lowercase()
        && reference
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(format!("référence de secret invalide : {reference:?}"))
    }
}

/// A value the vault accepts: not empty, 8 KiB at most, no control character (an
/// environment variable's value, typed or pasted on one line).
fn check_value(reference: &str, value: &SecretValue) -> Result<(), String> {
    let text = value.expose();
    if text.is_empty() {
        return Err(format!("secret {reference} : valeur vide"));
    }
    if text.len() > MAX_VALUE {
        return Err(format!("secret {reference} : valeur de plus de 8 Kio"));
    }
    if text.chars().any(char::is_control) {
        return Err(format!(
            "secret {reference} : la valeur contient un caractère de contrôle (retour à la ligne ?)"
        ));
    }
    Ok(())
}

/// Freeze the original canonical path's scope before quarantine. Do not resolve
/// it again: a different directory could subsequently appear at that location.
pub(crate) fn reset_account(original: &Path, reference: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(original.to_string_lossy().as_bytes());
    let scope: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("{reference}.{scope}")
}

pub(crate) fn remove_reset_keychain(original: &Path, reference: &str) -> Result<(), String> {
    check_reference(reference)?;
    // File-backed credentials move with data; tests never call the real keychain.
    if cfg!(all(target_os = "macos", not(test))) {
        keychain::remove(&reset_account(original, reference), reference)?;
    }
    Ok(())
}

impl Vault {
    /// The vault of this build on this machine: the keychain on macOS, private files
    /// elsewhere. Unit tests always get the file backend: they never write the user's
    /// keychain.
    pub fn for_machine(data_dir: &Path) -> Self {
        let backend = if cfg!(all(target_os = "macos", not(test))) {
            Backend::Keychain
        } else {
            Backend::File
        };
        Self {
            data_dir: data_dir.to_path_buf(),
            backend,
        }
    }

    /// The file backend, whatever the platform.
    pub fn file(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            backend: Backend::File,
        }
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// Keeps `value` under `reference`, replacing what was there.
    pub fn put(&self, reference: &str, value: &SecretValue) -> Result<(), String> {
        check_reference(reference)?;
        check_value(reference, value)?;
        match self.backend {
            Backend::File => file::put(&self.dir(), reference, value),
            Backend::Keychain => keychain::put(&self.account(reference), reference, value),
        }
    }

    /// The value under `reference`; `None` when there is none. A value the vault holds
    /// but cannot give (unreadable, empty, too open a file) is an error, never `None`.
    pub fn get(&self, reference: &str) -> Result<Option<SecretValue>, String> {
        check_reference(reference)?;
        let value = match self.backend {
            Backend::File => file::get(&self.dir(), reference)?,
            Backend::Keychain => keychain::get(&self.account(reference), reference)?,
        };
        match value {
            Some(value) => check_value(reference, &value).map(|()| Some(value)),
            None => Ok(None),
        }
    }

    /// Whether a value is under `reference`, without reading it: the keychain asks
    /// nobody for its attributes.
    pub fn contains(&self, reference: &str) -> Result<bool, String> {
        check_reference(reference)?;
        match self.backend {
            Backend::File => file::contains(&self.dir(), reference),
            Backend::Keychain => keychain::contains(&self.account(reference), reference),
        }
    }

    /// Removes the value under `reference`; false when there was none.
    pub fn remove(&self, reference: &str) -> Result<bool, String> {
        check_reference(reference)?;
        match self.backend {
            Backend::File => file::remove(&self.dir(), reference),
            Backend::Keychain => keychain::remove(&self.account(reference), reference),
        }
    }

    fn dir(&self) -> PathBuf {
        self.data_dir.join(DIR)
    }

    /// The keychain account of `reference`: the reference and the data directory it
    /// serves, so that two data directories of one user (the app's, a test's, a dev
    /// one) never share or remove each other's secrets.
    fn account(&self, reference: &str) -> String {
        let dir = termorcharness_platform::canonicalize(&self.data_dir)
            .unwrap_or_else(|_| self.data_dir.clone());
        reset_account(&dir, reference)
    }
}

mod file {
    use super::*;

    fn path(dir: &Path, reference: &str) -> PathBuf {
        dir.join(reference)
    }

    pub fn put(dir: &Path, reference: &str, value: &SecretValue) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("secret {reference} non enregistré : {e}");
        termorcharness_platform::private_dir(dir).map_err(failed)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let temp = dir.join(format!(".{reference}.{}.{nanos}.tmp", std::process::id()));
        let written = (|| {
            let mut file = termorcharness_platform::private_file(
                std::fs::OpenOptions::new().write(true).create_new(true),
            )
            .open(&temp)?;
            file.write_all(value.expose().as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&temp, path(dir, reference))?;
            // The rename itself survives a crash once the folder is synced.
            #[cfg(unix)]
            std::fs::File::open(dir)?.sync_all()?;
            Ok(())
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(failed(e));
        }
        Ok(())
    }

    pub fn get(dir: &Path, reference: &str) -> Result<Option<SecretValue>, String> {
        let path = path(dir, reference);
        let unreadable = |why: String| format!("secret {reference} illisible : {why}");
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unreadable(e.to_string())),
        };
        if !meta.file_type().is_file() {
            return Err(unreadable("pas un fichier ordinaire".into()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(unreadable(
                    "lisible par d’autres que toi : remets-le en 0600 ou enregistre-le de nouveau"
                        .into(),
                ));
            }
        }
        let mut bytes = Vec::new();
        std::fs::File::open(&path)
            .and_then(|f| f.take(MAX_VALUE as u64 + 1).read_to_end(&mut bytes))
            .map_err(|e| unreadable(e.to_string()))?;
        match String::from_utf8(bytes) {
            Ok(text) => Ok(Some(SecretValue::new(text))),
            Err(e) => {
                let mut bytes = e.into_bytes();
                bytes.fill(0);
                Err(unreadable("pas du texte UTF-8".into()))
            }
        }
    }

    pub fn contains(dir: &Path, reference: &str) -> Result<bool, String> {
        match std::fs::symlink_metadata(path(dir, reference)) {
            Ok(meta) => Ok(meta.file_type().is_file()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("secret {reference} illisible : {e}")),
        }
    }

    pub fn remove(dir: &Path, reference: &str) -> Result<bool, String> {
        match std::fs::remove_file(path(dir, reference)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("secret {reference} non retiré : {e}")),
        }
    }
}

#[cfg(target_os = "macos")]
mod keychain {
    use super::*;
    use security_framework::item::{ItemClass, ItemSearchOptions};
    use security_framework::passwords;

    const SERVICE: &str = "termorcharness";
    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;

    fn failed(reference: &str, what: &str, e: security_framework::base::Error) -> String {
        let message = e.message().unwrap_or_default();
        format!(
            "trousseau : secret {reference} {what} ({message}, code {})",
            e.code()
        )
    }

    pub fn put(account: &str, reference: &str, value: &SecretValue) -> Result<(), String> {
        passwords::set_generic_password(SERVICE, account, value.expose().as_bytes())
            .map_err(|e| failed(reference, "non enregistré", e))
    }

    pub fn get(account: &str, reference: &str) -> Result<Option<SecretValue>, String> {
        match passwords::get_generic_password(SERVICE, account) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => Ok(Some(SecretValue::new(text))),
                Err(e) => {
                    let mut bytes = e.into_bytes();
                    bytes.fill(0);
                    Err(format!(
                        "trousseau : secret {reference} illisible (pas du texte UTF-8)"
                    ))
                }
            },
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(failed(reference, "illisible", e)),
        }
    }

    pub fn contains(account: &str, reference: &str) -> Result<bool, String> {
        let found = ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(SERVICE)
            .account(account)
            .load_attributes(true)
            .search();
        match found {
            Ok(items) => Ok(!items.is_empty()),
            Err(e) if e.code() == NOT_FOUND => Ok(false),
            Err(e) => Err(failed(reference, "illisible", e)),
        }
    }

    pub fn remove(account: &str, reference: &str) -> Result<bool, String> {
        match passwords::delete_generic_password(SERVICE, account) {
            Ok(()) => Ok(true),
            Err(e) if e.code() == NOT_FOUND => Ok(false),
            Err(e) => Err(failed(reference, "non retiré", e)),
        }
    }
}

/// No keychain backend off macOS: [`Vault::for_machine`] never picks it there.
#[cfg(not(target_os = "macos"))]
mod keychain {
    use super::*;

    const ABSENT: &str = "pas de trousseau pris en charge sur cette machine";

    pub fn put(_: &str, _: &str, _: &SecretValue) -> Result<(), String> {
        Err(ABSENT.into())
    }

    pub fn get(_: &str, _: &str) -> Result<Option<SecretValue>, String> {
        Err(ABSENT.into())
    }

    pub fn contains(_: &str, _: &str) -> Result<bool, String> {
        Err(ABSENT.into())
    }

    pub fn remove(_: &str, _: &str) -> Result<bool, String> {
        Err(ABSENT.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE: &str = "fake-vault-value-0123456789";

    fn fake() -> SecretValue {
        SecretValue::new(FAKE.into())
    }

    #[test]
    fn the_file_backend_keeps_a_private_file_written_whole() {
        let data = tempfile::tempdir().unwrap();
        let vault = Vault::file(data.path());
        assert_eq!(vault.backend(), Backend::File);
        let reference = "provider-env-claude-api-anthropic_api_key";
        assert!(vault.get(reference).unwrap().is_none());
        assert!(!vault.contains(reference).unwrap());

        vault.put(reference, &fake()).unwrap();
        assert!(vault.contains(reference).unwrap());
        assert_eq!(vault.get(reference).unwrap().unwrap().expose(), FAKE);
        // Replaced whole, and nothing left behind.
        vault
            .put(
                reference,
                &SecretValue::new("fake-rotated-value-987654".into()),
            )
            .unwrap();
        assert_eq!(
            vault.get(reference).unwrap().unwrap().expose(),
            "fake-rotated-value-987654"
        );
        let dir = data.path().join(DIR);
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [reference], "no temporary file left");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join(reference)), 0o600);
            // A file opened to others is refused, not read.
            std::fs::set_permissions(dir.join(reference), std::fs::Permissions::from_mode(0o644))
                .unwrap();
            let error = vault.get(reference).unwrap_err();
            assert!(!error.contains("fake-rotated"), "{error}");
        }

        assert!(vault.remove(reference).unwrap());
        assert!(!vault.remove(reference).unwrap());
        assert!(vault.get(reference).unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_a_secret_is_never_followed() {
        let data = tempfile::tempdir().unwrap();
        let vault = Vault::file(data.path());
        let dir = data.path().join(DIR);
        termorcharness_platform::private_dir(&dir).unwrap();
        let elsewhere = data.path().join("elsewhere");
        std::fs::write(&elsewhere, FAKE).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.join("provider-env-x-k")).unwrap();
        let error = vault.get("provider-env-x-k").unwrap_err();
        assert!(error.contains("pas un fichier ordinaire"), "{error}");
        assert!(!vault.contains("provider-env-x-k").unwrap());
    }

    #[test]
    fn references_are_opaque_ids_and_values_one_clean_line() {
        let vault = Vault::file(tempfile::tempdir().unwrap().path());
        for bad in [
            "",
            "../termorcharness",
            "a/b",
            "Upper",
            "-lead",
            "with space",
            "dot.ted",
            &"a".repeat(129),
        ] {
            assert!(check_reference(bad).is_err(), "{bad:?}");
            assert!(vault.get(bad).is_err(), "{bad:?}");
            assert!(vault.put(bad, &fake()).is_err(), "{bad:?}");
        }
        let id = super::super::InstanceId::parse("claude-api").unwrap();
        assert_eq!(
            reference_for(&id, "ANTHROPIC_API_KEY").unwrap(),
            "provider-env-claude-api-anthropic_api_key"
        );
        for bad in ["", "two\nlines", "tab\there"] {
            let error = vault
                .put("provider-env-x-k", &SecretValue::new(bad.into()))
                .unwrap_err();
            assert!(error.starts_with("secret provider-env-x-k :"), "{error:?}");
        }
        let error = vault
            .put(
                "provider-env-x-k",
                &SecretValue::new("x".repeat(MAX_VALUE + 1)),
            )
            .unwrap_err();
        assert!(error.contains("8 Kio"));
    }

    #[test]
    fn neither_debug_nor_errors_show_a_value() {
        let data = tempfile::tempdir().unwrap();
        let vault = Vault::file(data.path());
        vault.put("provider-env-x-k", &fake()).unwrap();
        let value = vault.get("provider-env-x-k").unwrap().unwrap();
        let shown = format!("{vault:?} {value:?} {:?}", Some(&value));
        assert!(!shown.contains(FAKE), "{shown}");
        // An empty file is an error naming the reference, never an empty key.
        std::fs::write(data.path().join(DIR).join("provider-env-x-k"), "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = data.path().join(DIR).join("provider-env-x-k");
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let error = vault.get("provider-env-x-k").unwrap_err();
        assert!(
            error.contains("provider-env-x-k") && error.contains("vide"),
            "{error}"
        );
    }

    /// The macOS keychain, by hand only: it writes a fake item in the user's login
    /// keychain and removes it. `cargo test -p termorcharness-host keychain_round_trip -- --ignored`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn keychain_round_trip() {
        let data = tempfile::tempdir().unwrap();
        let vault = Vault {
            data_dir: data.path().to_path_buf(),
            backend: Backend::Keychain,
        };
        let reference = "provider-env-termorcharness-test-fake_key";
        assert!(!vault.contains(reference).unwrap());
        vault.put(reference, &fake()).unwrap();
        assert!(vault.contains(reference).unwrap());
        assert_eq!(vault.get(reference).unwrap().unwrap().expose(), FAKE);
        // Another data directory does not see it.
        let other = Vault {
            data_dir: tempfile::tempdir().unwrap().path().to_path_buf(),
            backend: Backend::Keychain,
        };
        assert!(other.get(reference).unwrap().is_none());
        assert!(vault.remove(reference).unwrap());
        assert!(vault.get(reference).unwrap().is_none());
        assert!(!data.path().join(DIR).exists(), "nothing on disk");
    }
}
