//! The machine's own Claude Code sign-in under the engine sandbox of Linux
//! (`accounts::CLI_UNCONFINABLE`): it starts nothing there, the default account does not
//! borrow it, and an account of orcharness's runs on what Claude Code keeps in its own
//! folder, with no token handed to it. A fake Claude Code records what it gets.
//!
//! Its own binary: it points `HOME` at a temporary folder, once, for every test here.
#![cfg(target_os = "linux")]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;

use orcharness_kernel_engine_claude::accounts::{AccountId, CLI_UNCONFINABLE_REASON};
use orcharness_kernel_engine_claude::engine::ClaudeEngine;
use orcharness_kernel_engine_claude::{ClaudeConfig, EngineSandbox};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

static SERIAL: Mutex<()> = Mutex::new(());

const TOKEN: &str = "fake-access-never-read";
const TURN: Duration = Duration::from_secs(5);

/// The fake HOME of this binary, its Claude Code signed in.
fn home() -> &'static Path {
    static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".claude")).unwrap();
        std::fs::write(
            home.path().join(".claude/.credentials.json"),
            format!(r#"{{"claudeAiOauth":{{"accessToken":"{TOKEN}"}}}}"#),
        )
        .unwrap();
        std::env::set_var("HOME", home.path());
        home
    })
    .path()
}

/// A fake Claude Code: `auth status --json` is signed in as `cli@example.test` on the CLI's
/// configuration (no `CLAUDE_CONFIG_DIR`), as `own@example.test` in a folder that holds
/// `signed-in`, else signed out; anything else records its environment in its folder.
fn fake(dir: &Path) -> PathBuf {
    let path = dir.join("claude");
    let script = r#"#!/bin/sh
case "$1 $2 $3" in
"auth status --json")
  if [ -z "$CLAUDE_CONFIG_DIR" ]; then address=cli
  elif [ -e "$CLAUDE_CONFIG_DIR/signed-in" ]; then address=own
  else echo '{"loggedIn": false, "authMethod": "none"}'; exit 1; fi
  echo "{\"loggedIn\": true, \"authMethod\": \"claude.ai\", \"email\": \"$address@example.test\"}" ;;
*)
  env > "${CLAUDE_CONFIG_DIR-$HOME}/engine-env" ;;
esac
"#;
    executable_fixture::write(&path, script.to_owned(), 0o755);
    path
}

struct Setup {
    _guard: std::sync::MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
}

impl Setup {
    fn new() -> Option<Self> {
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        let _ = std::fs::remove_file(home().join("engine-env"));
        let dir = tempfile::tempdir().unwrap();
        fake(dir.path());
        Some(Self { _guard: guard, dir })
    }

    fn config(&self, account: &AccountId, sandboxed: bool) -> ClaudeConfig {
        let mut config = ClaudeConfig::for_account(&self.dir.path().join("data"), account);
        config.program = vec![self.dir.path().join("claude").into()];
        config.sandbox = sandboxed.then(EngineSandbox::default);
        config.request_timeout = Duration::from_secs(10);
        config
    }
}

fn refused(config: ClaudeConfig) -> String {
    match ClaudeEngine::connect(config, TURN) {
        Ok(_) => panic!("started without a login it may use"),
        Err(error) => error.0,
    }
}

#[test]
fn the_cli_login_starts_nothing_under_the_engine_sandbox() {
    let Some(setup) = Setup::new() else { return };
    let config = setup.config(&AccountId::cli(), true);
    assert_eq!(refused(config.clone()), CLI_UNCONFINABLE_REASON);
    let error = config.base_command().unwrap_err().to_string();
    assert_eq!(error, CLI_UNCONFINABLE_REASON);
    // Before a message as at the start: the window prepares sessions ahead.
    let started = ClaudeEngine::connect_started(config, TURN, setup.dir.path().to_path_buf());
    assert_eq!(started.err().unwrap().0, CLI_UNCONFINABLE_REASON);
    assert!(!home().join("engine-env").exists());
}

#[test]
fn the_default_account_runs_on_its_own_login_alone_and_gets_no_token() {
    let Some(setup) = Setup::new() else { return };
    let config = setup.config(&AccountId::default(), true);
    // The CLI is signed in, and it changes nothing here: the way in is said.
    let error = refused(config.clone());
    assert!(
        error.contains("no Claude account signed in") && error.contains("engine sandbox"),
        "{error}"
    );
    std::fs::create_dir_all(&config.config_dir).unwrap();
    std::fs::write(config.config_dir.join("signed-in"), "").unwrap();
    let engine = ClaudeEngine::connect(config.clone(), TURN).unwrap();
    assert_eq!(engine.account.email.as_deref(), Some("own@example.test"));

    let output = config.base_command().unwrap().arg("-p").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let env = std::fs::read_to_string(config.config_dir.join("engine-env")).unwrap();
    assert!(
        !env.contains(TOKEN) && !env.contains("OAUTH_TOKEN"),
        "{env}"
    );
    let folder = format!("CLAUDE_CONFIG_DIR={}", config.config_dir.display());
    assert!(env.lines().any(|line| line == folder), "{env}");
}

/// The engine sandbox turned off: Claude Code reads its own login in place, as in a terminal.
#[test]
fn without_the_engine_sandbox_the_default_account_borrows_the_cli_login_in_place() {
    let Some(setup) = Setup::new() else { return };
    let config = setup.config(&AccountId::default(), false);
    let engine = ClaudeEngine::connect(config.clone(), TURN).unwrap();
    assert_eq!(engine.account.email.as_deref(), Some("cli@example.test"));
    let cli = config.on_cli_login().unwrap();
    let output = cli.base_command().unwrap().arg("-p").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let env = std::fs::read_to_string(home().join("engine-env")).unwrap();
    assert!(
        !env.contains(TOKEN) && !env.contains("CLAUDE_CONFIG_DIR"),
        "{env}"
    );
    // A chosen account never borrows it: signed out, it is refused.
    let work = AccountId::parse("travail-1").unwrap();
    let work = setup.config(&work, false);
    assert!(work.on_cli_login().is_none());
    refused(work);
}
