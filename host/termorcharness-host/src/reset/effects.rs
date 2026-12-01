//! External cleanup is injectable: reset tests never call the machine keychain or CLI.
use super::{fs, manifest::Manifest};
use std::path::Path;

pub(super) trait Effects {
    fn logout(&self, original: &Path, account: &str) -> Result<(), String>;
    fn remove_key(&self, original: &Path, reference: &str) -> Result<(), String>;
    fn git(
        &self,
        common: &Path,
        worktrees: &Path,
        tasks: &std::collections::BTreeSet<String>,
    ) -> Result<(), String>;
}

pub(super) struct System;

impl Effects for System {
    fn logout(&self, original: &Path, account: &str) -> Result<(), String> {
        use termorcharness_engine_claude::{
            accounts::{account_dir, AccountId},
            ClaudeConfig,
        };
        let id = AccountId::parse(account).map_err(|e| e.to_string())?;
        if id.is_cli() || account == "codex-cli" {
            return Err("compte emprunté : déconnexion refusée".into());
        }
        let home = account_dir(original, &id);
        if fs::exists(original)? {
            fs::plain_dir(original)?;
        }
        // Missing after an interrupted purge: preserve the original config path for
        // Claude's keychain scope, and never let a substituted symlink escape it.
        if fs::exists(&home)? {
            fs::plain_dir(&home)?;
        }
        if !id.is_default() && fs::exists(&original.join("claude-accounts"))? {
            fs::plain_dir(&original.join("claude-accounts"))?;
        }
        let mut config = ClaudeConfig::for_account(original, &id);
        config.request_timeout = std::time::Duration::from_secs(30);
        termorcharness_engine_claude::auth::logout(&config).map_err(|e| e.to_string())
    }

    fn remove_key(&self, original: &Path, reference: &str) -> Result<(), String> {
        crate::providers::vault::remove_reset_keychain(original, reference)
    }

    fn git(
        &self,
        common: &Path,
        worktrees: &Path,
        tasks: &std::collections::BTreeSet<String>,
    ) -> Result<(), String> {
        fs::protect(common)?;
        termorcharness_git::reset_repository(common, worktrees, tasks).map_err(|e| e.to_string())
    }
}

pub(super) fn run(
    manifest: &mut Manifest,
    phase: &str,
    effects: &impl Effects,
) -> Result<(), String> {
    let mut results = Vec::new();
    match phase {
        "claude_logout" => {
            for account in &manifest.claude_accounts {
                results.push((
                    format!("Claude Code · compte {account}"),
                    effects.logout(&manifest.original, account),
                ));
            }
        }
        "keychain" => {
            for reference in &manifest.keychain_references {
                results.push((
                    format!("trousseau · {reference}"),
                    effects.remove_key(&manifest.original, reference),
                ));
            }
        }
        "git" => {
            for common in &manifest.repositories {
                results.push((
                    format!("Git · {}", common.display()),
                    effects.git(
                        common,
                        &manifest.original.join("worktrees"),
                        &manifest
                            .repository_tasks
                            .get(common)
                            .cloned()
                            .unwrap_or_default(),
                    ),
                ));
            }
        }
        "quarantine" => fs::quarantine(&manifest.original, &manifest.quarantine)?,
        "purge" => fs::purge(&manifest.quarantine)?,
        _ => return Err(format!("phase de réinitialisation inconnue : {phase}")),
    }
    for (name, result) in results {
        if let Err(reason) = result {
            let leftover = format!("{name} : {reason}");
            if !manifest.leftovers.contains(&leftover) {
                manifest.leftovers.push(leftover);
            }
        }
    }
    Ok(())
}
