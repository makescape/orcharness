//! `login`, `logout`, `status`: accounts of the official CLIs, never their secrets.
use crate::cli::Options;
use crate::engines::require_sandbox;
use crate::runs::harness;
use crate::term::{paint, AMBER, BOLD, GREEN, RED};
use orcharness_kernel::claude;
use orcharness_kernel::codex::auth::{self, LoginPrompt};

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
        println!(
            "Already logged in to Claude ({}).",
            claude_account(&current)
        );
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
                            "Already logged in through Claude Code ({}): orcharness uses this login. \
                             For a separate account: orcharness-kernel login --engine claude --account default",
                            claude_account(&status)
                        );
                        return Ok(());
                    }
                    Err(reason) if status.logged_in => println!(
                        "{}: {reason}. Logging in a orcharness account instead.",
                        paint(AMBER, "Claude Code's login cannot be used")
                    ),
                    _ => {}
                }
            }
        }
    }
    println!(
        "Logging in through Claude Code (`claude auth login`), account isolated in {}",
        config.config_dir.display()
    );
    let mut sign_in = config.clone();
    if CLAUDE_SIGN_IN_NEEDS_THE_HOST {
        sign_in.sandbox = None;
    }
    claude::auth::login(&sign_in, options.console).map_err(|e| e.to_string())?;
    let status = claude::auth::status(&config).map_err(|e| e.to_string())?;
    if !status.logged_in {
        return Err("claude auth login ended without a logged-in account".into());
    }
    println!(
        "{} {} · tokens kept by Claude Code {}",
        paint(GREEN, "✓ Logged in to Claude:"),
        claude_account(&status),
        if cfg!(target_os = "macos") {
            "(macOS keychain)".to_owned()
        } else {
            format!("in {}", config.config_dir.display())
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
            Err("--codex-home and --account exclude each other".into())
        }
        Some(orcharness_kernel::codex::accounts::DEFAULT_ACCOUNT) => Ok(true),
        Some(other) => Err(format!(
            "--account with Codex: only \"default\", the account orcharness manages (not {other})"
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
    // orcharness's own home is signed in, never the CLI's login.
    let cli_home = config.cli_home.take();
    let mut server = config.connect().map_err(|e| e.to_string())?;
    let current = auth::account(&mut server).map_err(|e| e.to_string())?;
    if current.is_chatgpt() {
        println!(
            "Already logged in to ChatGPT ({}, plan {}).",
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
        let cli = orcharness_kernel::codex::CodexConfig {
            cli_home: Some(home.clone()),
            ..config.clone()
        };
        if cli.cli_login_usable() {
            println!(
                "Already logged in to ChatGPT through the Codex CLI ({}): orcharness uses this login.",
                home.join("auth.json").display()
            );
            return Ok(());
        }
        println!(
            "{}: its session expired and was not renewed (run `codex` once to renew it). Logging in a orcharness account instead.",
            paint(AMBER, "The Codex CLI's login cannot be used")
        );
    }
    let account = auth::login(
        &mut server,
        options.device || auth::DEVICE_CODE_ONLY,
        auth::LOGIN_TIMEOUT,
        |prompt| match prompt {
            LoginPrompt::Browser { url } => {
                println!("Opening the browser to log in to ChatGPT...\nIf nothing opens: {url}");
                let _ = orcharness_kernel_platform::open_https(url);
            }
            LoginPrompt::DeviceCode { url, code } => {
                println!("Open {url} and enter the code {}", paint(BOLD, code))
            }
        },
    )
    .map_err(|e| e.to_string())?;
    println!(
        "{} {} · plan {} · tokens kept by Codex in {}",
        paint(GREEN, "✓ Logged in to ChatGPT:"),
        account.email.as_deref().unwrap_or("?"),
        account.plan.as_deref().unwrap_or("?"),
        match config.credentials_store.as_deref() {
            Some("keyring") => "the macOS keychain".to_string(),
            _ => config.codex_home.display().to_string(),
        }
    );
    Ok(())
}

pub fn logout(options: &Options) -> Result<(), String> {
    require_sandbox()?;
    if options.kind()?.is_claude() {
        claude::auth::logout(&options.claude()?).map_err(|e| e.to_string())?;
        println!("Logged out of Claude.");
        return Ok(());
    }
    codex_account_named(options)?;
    let mut config = options.codex()?;
    // Only orcharness's own home: the CLI's login belongs to the CLI.
    config.cli_home = None;
    let mut server = config.connect().map_err(|e| e.to_string())?;
    auth::logout(&mut server).map_err(|e| e.to_string())?;
    println!("Logged out.");
    Ok(())
}

pub fn status(options: &Options) -> Result<(), String> {
    let (codex, claude) = match options.engine.as_deref() {
        None => (true, true),
        Some("codex") => (true, false),
        Some("claude") => (false, true),
        Some(other) => return Err(format!("status --engine {other}: expected codex or claude")),
    };
    let harness = harness(options)?;
    let s = harness.status();
    println!(
        "Python:    {}",
        s.python
            .as_deref()
            .unwrap_or("missing (ORCHARNESS_KERNEL_PYTHON)")
    );
    println!(
        "Sandbox:   {}",
        s.sandbox.unwrap_or("none: execution refused")
    );
    println!("Data:      {}", s.data_dir);
    // Accounts are read through app-server and Claude Code: none starts without the sandbox.
    if s.sandbox.is_none() {
        println!("Accounts:  not read, no engine started without a sandbox");
        return Ok(());
    }
    if codex {
        codex_status(options)?;
    }
    if claude {
        claude_status(options)?;
    }
    Ok(())
}

fn codex_status(options: &Options) -> Result<(), String> {
    let config = options.codex()?;
    let salt = std::env::var("ORCHARNESS_KERNEL_BENCH_ACCOUNT_SALT")
        .ok()
        .filter(|value| value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit()));
    let cli_account_id = || {
        let home = config.cli_home.as_deref()?;
        auth::read_cli_login(home).map(|login| login.account_id)
    };
    let before = salt.as_ref().and_then(|_| cli_account_id());
    println!("Codex:     CODEX_HOME {}", config.codex_home.display());
    match config.connect() {
        Err(e) => println!("ChatGPT:   {}", paint(RED, &e.to_string())),
        Ok(mut server) => {
            let account = auth::account(&mut server).map_err(|e| e.to_string())?;
            if account.is_chatgpt() {
                println!(
                    "ChatGPT:   {} · plan {}{}",
                    if salt.is_some() {
                        "connected"
                    } else {
                        account.email.as_deref().unwrap_or("?")
                    },
                    account.plan.as_deref().unwrap_or("?"),
                    if server.borrows_cli_login() {
                        " · through the Codex CLI (the CLI's login)"
                    } else {
                        ""
                    }
                );
                match auth::rate_limits(&mut server) {
                    Ok(limits) => {
                        for line in quota_lines(&limits) {
                            println!("Quotas:    {line}");
                        }
                    }
                    Err(e) => println!("Quotas:    {e}"),
                }
                let stable_id = before.filter(|id| {
                    server.borrows_cli_login() && cli_account_id().as_ref() == Some(id)
                });
                if let Some((salt, id)) = salt.zip(stable_id) {
                    use sha2::{Digest, Sha256};
                    let digest = Sha256::new().chain_update(salt).chain_update(id).finalize();
                    println!("Account fingerprint: {digest:x}");
                }
            } else {
                println!(
                    "ChatGPT:   {} (run `orcharness-kernel login`)",
                    paint(AMBER, "not logged in")
                );
            }
        }
    }
    Ok(())
}

fn claude_status(options: &Options) -> Result<(), String> {
    let claude = options.claude()?;
    let home = if claude.account.is_cli() {
        "the CLI's account".to_owned()
    } else {
        format!("CLAUDE_CONFIG_DIR {}", claude.config_dir.display())
    };
    println!(
        "Claude:    {} · {home}",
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
            .map(|status| (cli, status))
    };
    match read {
        Err(e) => println!("Account:   {}", paint(RED, &e.to_string())),
        Ok(status) if status.logged_in => {
            println!("Account:   {}", claude_account(&status));
            if claude.account.is_cli() && options.engine.as_deref() == Some("claude") {
                print_cli_usability(&claude, &status);
            }
        }
        Ok(_) => match fallback() {
            Some((cli, status)) => {
                println!(
                    "Account:   {} · through Claude Code (the CLI's login)",
                    claude_account(&status)
                );
                if options.engine.as_deref() == Some("claude") {
                    print_cli_usability(&cli, &status);
                }
            }
            None => println!(
                "Account:   {} (run `orcharness-kernel login --engine claude`)",
                paint(AMBER, "not logged in")
            ),
        },
    }
    Ok(())
}

fn print_cli_usability(config: &claude::ClaudeConfig, status: &claude::auth::Status) {
    let usable = if status.auth_method.as_deref() == Some("claude.ai") {
        claude::accounts::cli_login_usable(config)
    } else {
        Err("Claude Code is not signed in to a Claude subscription".into())
    };
    match usable {
        Ok(()) => println!("Account usable: yes"),
        Err(reason) => println!("Account usable: no ({reason})"),
    }
}

/// `accounts`: the Claude accounts orcharness can run on, never their secrets.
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
            (None, claude::accounts::CLI_ACCOUNT) => "The CLI's account".into(),
            (None, _) => "Main".into(),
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
            Ok(_) => paint(AMBER, "not logged in"),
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
        "Account added: {} (orcharness-kernel login --engine claude --account {})",
        account.id, account.id
    );
    Ok(())
}

pub fn rename(options: &Options, id: &str, name: &str) -> Result<(), String> {
    let id = claude::accounts::AccountId::parse(id).map_err(|e| e.to_string())?;
    claude::accounts::rename(&options.data_dir(), &id, name).map_err(|e| e.to_string())?;
    println!("Account renamed.");
    Ok(())
}

/// The CLI has no session of its own running: nothing else to check.
pub fn remove(options: &Options, id: &str) -> Result<(), String> {
    require_sandbox()?;
    let id = claude::accounts::AccountId::parse(id).map_err(|e| e.to_string())?;
    let data = options.data_dir();
    let config = claude::ClaudeConfig::for_account(&data, &id);
    claude::accounts::remove(&config, &data).map_err(|e| e.to_string())?;
    println!("Account {id} logged out and removed.");
    Ok(())
}

/// `account/rateLimits/read` as lines: windows and credit balance only, never
/// the account or credit identifiers the response also carries.
fn quota_lines(limits: &serde_json::Value) -> Vec<String> {
    let window = |w: &serde_json::Value| -> Option<String> {
        let used = w.get("usedPercent")?.as_i64()?;
        let span = match w.get("windowDurationMins").and_then(|m| m.as_i64()) {
            Some(m) if m % 1440 == 0 => format!("{} d", m / 1440),
            Some(m) if m % 60 == 0 => format!("{} h", m / 60),
            Some(m) => format!("{m} min"),
            None => "?".into(),
        };
        Some(format!("{used}% over {span}"))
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
                    "no window".to_string()
                } else {
                    windows.join(", ")
                }
            );
            if let Some(credits) = snapshot.get("credits").filter(|c| !c.is_null()) {
                if credits["unlimited"] == true {
                    line += " · unlimited credits";
                } else if let Some(balance) = credits["balance"].as_str() {
                    line += &format!(" · credits {balance}");
                }
            }
            line
        })
        .collect();
    if limits["ordinaryUsageAllowed"] == false {
        lines.push("included usage blocked by the service".into());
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
            ["codex · 12% over 5 h, 3% over 7 d · credits 12.5000"]
        );
        assert!(!lines.join(" ").contains("secret") && !lines.join(" ").contains("ResetCredit"));
    }
}
