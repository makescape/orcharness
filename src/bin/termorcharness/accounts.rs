//! `login`, `logout`, `status`: accounts of the official CLIs, never their secrets.
use crate::cli::Options;
use crate::engines::require_sandbox;
use crate::runs::harness;
use crate::term::{paint, AMBER, BOLD, GREEN, RED};
use termorcharness::claude;
use termorcharness::codex::auth::{self, LoginPrompt};

/// The browser hands the login back on localhost, and an AppContainer receives
/// nothing from the host, loopback included. The official CLI then signs in
/// outside it, in the same isolated account directory, and runs no model.
const BROWSER_CALLBACK_NEEDS_THE_HOST: bool = cfg!(windows);

/// The same for `claude auth login` alone on Linux: the engine profile listens on no port
/// and opens no Unix socket (no browser through D-Bus), and the launcher runs the program
/// in a process group of its own, never the terminal's foreground one, so `claude auth
/// login` was stopped (SIGTTOU) at its first change of the terminal's modes, silently
/// (measured with 2.1.334, 02/12/2026). Its status reads stay in the sandbox.
const CLAUDE_SIGN_IN_NEEDS_THE_HOST: bool =
    BROWSER_CALLBACK_NEEDS_THE_HOST || cfg!(target_os = "linux");

pub fn claude_account(status: &claude::auth::Status) -> String {
    format!(
        "{} · {}",
        status.email.as_deref().unwrap_or("?"),
        status
            .subscription
            .as_deref()
            .or(status.auth_method.as_deref())
            .unwrap_or("?")
    )
}

pub fn login_claude(options: &Options) -> Result<(), String> {
    let config = options.claude()?;
    let current = claude::auth::status(&config).map_err(|e| e.to_string())?;
    if current.logged_in {
        println!("Déjà connecté à Claude ({}).", claude_account(&current));
        return Ok(());
    }
    // No account named: the default one runs on the CLI's login while it has none.
    if options.account.is_none() {
        if let Some(cli) = config.on_cli_login() {
            if let Ok(status) = claude::auth::cli_status(&cli) {
                // As a start would find it: its token readable, or renewed by the CLI.
                match claude::accounts::cli_login_usable(&cli) {
                    Ok(()) if status.logged_in => {
                        println!(
                            "Déjà connecté via Claude Code ({}) : termorcharness utilise ce login. \
                             Pour un compte à part : termorcharness login --engine claude --account default",
                            claude_account(&status)
                        );
                        return Ok(());
                    }
                    Err(reason) if status.logged_in => println!(
                        "{} : {reason}. Connexion d’un compte termorcharness à la place.",
                        paint(AMBER, "Le login de Claude Code ne sert pas")
                    ),
                    _ => {}
                }
            }
        }
    }
    println!(
        "Connexion par Claude Code (`claude auth login`), compte isolé dans {}",
        config.config_dir.display()
    );
    let mut sign_in = config.clone();
    if CLAUDE_SIGN_IN_NEEDS_THE_HOST {
        sign_in.sandbox = None;
    }
    claude::auth::login(&sign_in, options.console).map_err(|e| e.to_string())?;
    let status = claude::auth::status(&config).map_err(|e| e.to_string())?;
    if !status.logged_in {
        return Err("claude auth login terminé sans compte connecté".into());
    }
    println!(
        "{} {} · jetons gardés par Claude Code {}",
        paint(GREEN, "✓ Connecté à Claude :"),
        claude_account(&status),
        if cfg!(target_os = "macos") {
            "(trousseau macOS)".to_owned()
        } else {
            format!("dans {}", config.config_dir.display())
        }
    );
    Ok(())
}

/// Whether `--account` names Codex's managed account, checked before any profile is
/// chosen, for `login` and `logout` alike: `default` alone, and never with
/// `--codex-home`, a home that could be the CLI's, signed in as someone else.
fn codex_account_named(options: &Options) -> Result<bool, String> {
    match options.account.as_deref() {
        None => Ok(false),
        Some(_) if options.codex_home.is_some() => {
            Err("--codex-home et --account s’excluent".into())
        }
        Some(termorcharness::codex::accounts::DEFAULT_ACCOUNT) => Ok(true),
        Some(other) => Err(format!(
            "--account avec Codex : seul « default », le compte géré par termorcharness (pas {other})"
        )),
    }
}

/// `login` and `logout` start app-server or Claude Code: not without the sandbox.
pub fn login(options: &Options) -> Result<(), String> {
    require_sandbox()?;
    if options.kind()?.is_claude() {
        return login_claude(options);
    }
    // Named, the managed account is signed in even while the CLI's login would serve,
    // never the CLI's reported instead (its own login may be another identity).
    let named = codex_account_named(options)?;
    let mut config = options.codex()?;
    if BROWSER_CALLBACK_NEEDS_THE_HOST {
        config.sandbox = None;
    }
    // termorcharness's own home is signed in, never the CLI's login.
    let cli_home = config.cli_home.take();
    let mut server = config.connect().map_err(|e| e.to_string())?;
    let current = auth::account(&mut server).map_err(|e| e.to_string())?;
    if current.is_chatgpt() {
        println!(
            "Déjà connecté à ChatGPT ({}, offre {}).",
            current.email.as_deref().unwrap_or("?"),
            current.plan.as_deref().unwrap_or("?")
        );
        return Ok(());
    }
    // As a start decides: a home with any login of its own (an API key included) runs on
    // it, and the CLI's login is not even read.
    let cli_home = cli_home.filter(|_| current.kind.is_none() && !named);
    if let Some(home) = cli_home.filter(|home| auth::read_cli_login(home).is_some()) {
        // As a start would find it: renewed by the CLI first when about to expire.
        let cli = termorcharness::codex::CodexConfig {
            cli_home: Some(home.clone()),
            ..config.clone()
        };
        if cli.cli_login_usable() {
            println!(
                "Déjà connecté à ChatGPT via le CLI Codex ({}) : termorcharness utilise ce login.",
                home.join("auth.json").display()
            );
            return Ok(());
        }
        println!(
            "{} : sa session a expiré et ne s’est pas renouvelée (lance `codex` une fois pour la renouveler). Connexion d’un compte termorcharness à la place.",
            paint(AMBER, "Le login du CLI Codex ne sert pas")
        );
    }
    let account = auth::login(&mut server, options.device || auth::DEVICE_CODE_ONLY, auth::LOGIN_TIMEOUT, |prompt| match prompt {
        LoginPrompt::Browser { url } => {
            println!("Ouverture du navigateur pour se connecter à ChatGPT…\nSi rien ne s'ouvre : {url}");
            let _ = termorcharness_platform::open_https(url);
        }
        LoginPrompt::DeviceCode { url, code } => println!("Ouvre {url} et saisis le code {}", paint(BOLD, code)),
    })
    .map_err(|e| e.to_string())?;
    println!(
        "{} {} · offre {} · jetons gardés par Codex dans {}",
        paint(GREEN, "✓ Connecté à ChatGPT :"),
        account.email.as_deref().unwrap_or("?"),
        account.plan.as_deref().unwrap_or("?"),
        match config.credentials_store.as_deref() {
            Some("keyring") => "le trousseau macOS".to_string(),
            _ => config.codex_home.display().to_string(),
        }
    );
    Ok(())
}

pub fn logout(options: &Options) -> Result<(), String> {
    require_sandbox()?;
    if options.kind()?.is_claude() {
        claude::auth::logout(&options.claude()?).map_err(|e| e.to_string())?;
        println!("Déconnecté de Claude.");
        return Ok(());
    }
    codex_account_named(options)?;
    let mut config = options.codex()?;
    // Only termorcharness's own home: the CLI's login belongs to the CLI.
    config.cli_home = None;
    let mut server = config.connect().map_err(|e| e.to_string())?;
    auth::logout(&mut server).map_err(|e| e.to_string())?;
    println!("Déconnecté.");
    Ok(())
}

pub fn status(options: &Options) -> Result<(), String> {
    let harness = harness(options)?;
    let s = harness.status();
    println!(
        "Python   : {}",
        s.python
            .as_deref()
            .unwrap_or("absent (TERMORCHARNESS_PYTHON)")
    );
    println!(
        "Sandbox  : {}",
        s.sandbox.unwrap_or("aucune : exécution refusée")
    );
    println!("Données  : {}", s.data_dir);
    // Accounts are read through app-server and Claude Code: none starts without the sandbox.
    if s.sandbox.is_none() {
        println!("Comptes  : non lus, aucun moteur lancé sans sandbox");
        return Ok(());
    }
    let config = options.codex()?;
    println!("Codex    : CODEX_HOME {}", config.codex_home.display());
    match config.connect() {
        Err(e) => println!("ChatGPT  : {}", paint(RED, &e.to_string())),
        Ok(mut server) => {
            let account = auth::account(&mut server).map_err(|e| e.to_string())?;
            if account.is_chatgpt() {
                println!(
                    "ChatGPT  : {} · offre {}{}",
                    account.email.as_deref().unwrap_or("?"),
                    account.plan.as_deref().unwrap_or("?"),
                    if server.borrows_cli_login() {
                        " · via le CLI Codex (login du CLI)"
                    } else {
                        ""
                    }
                );
                match auth::rate_limits(&mut server) {
                    Ok(limits) => {
                        for line in quota_lines(&limits) {
                            println!("Quotas   : {line}");
                        }
                    }
                    Err(e) => println!("Quotas   : {e}"),
                }
            } else {
                println!(
                    "ChatGPT  : {} (lancer `termorcharness login`)",
                    paint(AMBER, "non connecté")
                );
            }
        }
    }
    let claude = options.claude()?;
    let home = if claude.account.is_cli() {
        "compte du CLI".to_owned()
    } else {
        format!("CLAUDE_CONFIG_DIR {}", claude.config_dir.display())
    };
    println!(
        "Claude   : {} · {home}",
        claude.program[0].to_string_lossy()
    );
    let read = if claude.account.is_cli() {
        claude::auth::cli_status(&claude)
    } else {
        claude::auth::status(&claude)
    };
    let fallback = || {
        let cli = claude.on_cli_login()?;
        claude::auth::cli_status(&cli)
            .ok()
            .filter(|status| status.logged_in)
    };
    match read {
        Err(e) => println!("Compte   : {}", paint(RED, &e.to_string())),
        Ok(status) if status.logged_in => println!("Compte   : {}", claude_account(&status)),
        Ok(_) => match fallback() {
            Some(status) => println!(
                "Compte   : {} · via Claude Code (login du CLI)",
                claude_account(&status)
            ),
            None => println!(
                "Compte   : {} (lancer `termorcharness login --engine claude`)",
                paint(AMBER, "non connecté")
            ),
        },
    }
    Ok(())
}

/// `accounts`: the Claude accounts termorcharness can run on, never their secrets.
pub fn list(options: &Options) -> Result<(), String> {
    let data = options.data_dir();
    let mut accounts = claude::accounts::list(&data).map_err(|e| e.to_string())?;
    if let Some(cli) = claude::accounts::cli_account(&data) {
        accounts.insert(0, cli);
    }
    for account in accounts {
        let id = account.id.as_str();
        let name = match (&account.label, id) {
            (Some(label), _) => label.clone(),
            (None, claude::accounts::CLI_ACCOUNT) => "Compte du CLI".into(),
            (None, _) => "Principal".into(),
        };
        let config = claude::ClaudeConfig::for_account(
            &data,
            &claude::accounts::AccountId::parse(id).map_err(|e| e.to_string())?,
        );
        let read = if config.account.is_cli() {
            claude::auth::cli_status(&config)
        } else {
            claude::auth::status(&config)
        };
        let state = match read {
            Ok(status) if status.logged_in => claude_account(&status),
            Ok(_) => paint(AMBER, "non connecté"),
            Err(e) => paint(RED, &e.to_string()),
        };
        let warning = account
            .error
            .map(|e| format!(" · {}", paint(AMBER, &e)))
            .unwrap_or_default();
        println!("{id:<24} {name} · {state}{warning}");
    }
    Ok(())
}

pub fn add(options: &Options, name: &str) -> Result<(), String> {
    let account = claude::accounts::create(&options.data_dir(), name).map_err(|e| e.to_string())?;
    println!(
        "Compte ajouté : {} (termorcharness login --engine claude --account {})",
        account.id, account.id
    );
    Ok(())
}

pub fn rename(options: &Options, id: &str, name: &str) -> Result<(), String> {
    let id = claude::accounts::AccountId::parse(id).map_err(|e| e.to_string())?;
    claude::accounts::rename(&options.data_dir(), &id, name).map_err(|e| e.to_string())?;
    println!("Compte renommé.");
    Ok(())
}

/// The CLI has no session of its own running: nothing else to check.
pub fn remove(options: &Options, id: &str) -> Result<(), String> {
    require_sandbox()?;
    let id = claude::accounts::AccountId::parse(id).map_err(|e| e.to_string())?;
    let data = options.data_dir();
    let config = claude::ClaudeConfig::for_account(&data, &id);
    claude::accounts::remove(&config, &data).map_err(|e| e.to_string())?;
    println!("Compte {id} déconnecté et retiré.");
    Ok(())
}

/// `account/rateLimits/read` as lines: windows and credit balance only, never
/// the account or credit identifiers the response also carries.
fn quota_lines(limits: &serde_json::Value) -> Vec<String> {
    let window = |w: &serde_json::Value| -> Option<String> {
        let used = w.get("usedPercent")?.as_i64()?;
        let span = match w.get("windowDurationMins").and_then(|m| m.as_i64()) {
            Some(m) if m % 1440 == 0 => format!("{} j", m / 1440),
            Some(m) if m % 60 == 0 => format!("{} h", m / 60),
            Some(m) => format!("{m} min"),
            None => "?".into(),
        };
        Some(format!("{used} % sur {span}"))
    };
    let mut snapshots: Vec<&serde_json::Value> = Vec::new();
    match limits
        .get("rateLimitsByLimitId")
        .and_then(|m| m.as_object())
    {
        Some(by_id) if !by_id.is_empty() => snapshots.extend(by_id.values()),
        _ => snapshots.extend(limits.get("rateLimits")),
    }
    let mut lines: Vec<String> = snapshots
        .iter()
        .map(|snapshot| {
            let name = snapshot
                .get("limitName")
                .or_else(|| snapshot.get("limitId"))
                .and_then(|n| n.as_str())
                .unwrap_or("codex");
            let windows: Vec<String> = ["primary", "secondary"]
                .iter()
                .filter_map(|k| snapshot.get(*k).and_then(window))
                .collect();
            let mut line = format!(
                "{name} · {}",
                if windows.is_empty() {
                    "aucune fenêtre".to_string()
                } else {
                    windows.join(", ")
                }
            );
            if let Some(credits) = snapshot.get("credits").filter(|c| !c.is_null()) {
                if credits["unlimited"] == true {
                    line += " · crédits illimités";
                } else if let Some(balance) = credits["balance"].as_str() {
                    line += &format!(" · crédits {balance}");
                }
            }
            line
        })
        .collect();
    if limits["ordinaryUsageAllowed"] == false {
        lines.push("usage inclus bloqué par le service".into());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::quota_lines;
    use serde_json::json;

    #[test]
    fn quotas_show_windows_and_credits_but_no_identifier() {
        let limits = json!({
            "accountId": "acct-secret-1",
            "ordinaryUsageAllowed": true,
            "rateLimitResetCredits": { "credits": [{ "id": "RateLimitResetCredit_x" }] },
            "rateLimits": {
                "limitId": "codex",
                "primary": { "usedPercent": 12, "windowDurationMins": 300 },
                "secondary": { "usedPercent": 3, "windowDurationMins": 10080 },
                "credits": { "balance": "12.5000", "hasCredits": true, "unlimited": false }
            }
        });
        let lines = quota_lines(&limits);
        assert_eq!(
            lines,
            ["codex · 12 % sur 5 h, 3 % sur 7 j · crédits 12.5000"]
        );
        assert!(!lines.join(" ").contains("secret") && !lines.join(" ").contains("ResetCredit"));
    }
}
