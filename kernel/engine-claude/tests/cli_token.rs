//! The CLI's login under the engine sandbox on Linux (`accounts::CLI_TOKEN_ONLY`): Claude
//! Code runs in orcharness's `claude-cli` with the CLI's current access token alone,
//! renewed first by the CLI itself on the host when it is about to expire. A fake Claude
//! Code records what it gets; the tokens are fakes.
//!
//! Its own binary: it points `HOME` at a temporary folder, once, for every test here.
#![cfg(target_os = "linux")]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;

use orcharness_kernel_engine_claude::accounts::{AccountId, CLI_RENEW_FAILED};
use orcharness_kernel_engine_claude::engine::ClaudeEngine;
use orcharness_kernel_engine_claude::{ClaudeConfig, EngineSandbox, Mode};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static SERIAL: Mutex<()> = Mutex::new(());

const REFRESH: &str = "fake-refresh-never-leaves";

/// The fake HOME of this binary, with the CLI's `~/.claude`.
fn home() -> &'static Path {
    static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".claude")).unwrap();
        std::env::set_var("HOME", home.path());
        home
    })
    .path()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn credentials(access: &str, expires_in: Duration, minus: bool) -> String {
    let span = expires_in.as_millis() as i64;
    let at = if minus {
        now_ms() - span
    } else {
        now_ms() + span
    };
    format!(
        r#"{{"claudeAiOauth":{{"accessToken":"{access}","refreshToken":"{REFRESH}","expiresAt":{at},"scopes":["user:inference"]}}}}"#
    )
}

/// A fake Claude Code: `auth status --json` signed in on the CLI's configuration (no
/// `CLAUDE_CONFIG_DIR`) unless `$HOME/cli-signed-out` exists, or with a token, in a folder
/// signed in of its own (`signed-in` there) as `own@example.test`, else signed out; `auth status
/// --text` renews the CLI's credentials as `$HOME/renew-mode` says (`none`: fails, the
/// renewed token on its stderr; `loud`: renews, prints, yet exits 1; `silent`: renews and
/// prints nothing), and says where it ran; `crash` writes its token on
/// stderr and fails; anything else records its environment in its `CLAUDE_CONFIG_DIR`.
fn fake(dir: &Path) -> PathBuf {
    let renewed = credentials("fake-access-renewed", Duration::from_secs(8 * 3600), false);
    let path = dir.join("claude");
    let script = format!(
        r#"#!/bin/sh
case "$1 $2 $3" in
"auth status --json")
  if [ -n "$CLAUDE_CONFIG_DIR" ] && [ -e "$CLAUDE_CONFIG_DIR/signed-in" ]; then
    echo '{{"loggedIn": true, "authMethod": "claude.ai", "email": "own@example.test", "subscriptionType": "pro"}}'; exit 0
  fi
  if {{ [ -n "$CLAUDE_CONFIG_DIR" ] && [ -z "$CLAUDE_CODE_OAUTH_TOKEN" ]; }} || {{ [ -z "$CLAUDE_CONFIG_DIR" ] && [ -e "$HOME/cli-signed-out" ]; }}; then
    echo '{{"loggedIn": false, "authMethod": "none"}}'; exit 1
  fi
  echo '{{"loggedIn": true, "authMethod": "claude.ai", "email": "cli@example.test", "subscriptionType": "max"}}' ;;
"auth status --text")
  echo "HOME=$HOME CLAUDE_CONFIG_DIR=${{CLAUDE_CONFIG_DIR-unset}}" >> "$HOME/renewals"
  mode=; [ -e "$HOME/renew-mode" ] && read -r mode < "$HOME/renew-mode"
  if [ "$mode" = none ]; then echo "refused fake-access-renewed" >&2; exit 1; fi
  echo '{renewed}' > "$HOME/.claude/.credentials.json"
  [ "$mode" = silent ] && exit 0
  echo "Login method: Claude Max"
  [ "$mode" = loud ] && exit 1
  exit 0 ;;
"crash  ")
  echo "boom $CLAUDE_CODE_OAUTH_TOKEN" >&2; exit 3 ;;
*)
  env > "$CLAUDE_CONFIG_DIR/engine-env" ;;
esac
"#
    );
    executable_fixture::write(&path, script, 0o755);
    path
}

struct Setup {
    _guard: std::sync::MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
    config: ClaudeConfig,
}

impl Setup {
    /// The CLI's account under the engine sandbox, its credentials expiring as given.
    fn new(access: &str, expires_in: Duration, expired: bool) -> Option<Self> {
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        let home = home();
        for leftover in ["renewals", "renew-mode", "cli-signed-out"] {
            let _ = std::fs::remove_file(home.join(leftover));
        }
        std::fs::write(
            home.join(".claude/.credentials.json"),
            credentials(access, expires_in, expired),
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::for_account(&dir.path().join("data"), &AccountId::cli());
        config.program = vec![fake(dir.path()).into()];
        config.sandbox = Some(EngineSandbox::default());
        config.request_timeout = Duration::from_secs(10);
        Some(Self {
            _guard: guard,
            dir,
            config,
        })
    }

    fn claude_cli(&self) -> PathBuf {
        self.dir.path().join("data/claude-cli")
    }

    /// Runs the engine's command once; what it recorded of its environment.
    fn run(&self) -> Result<String, String> {
        let output = self
            .config
            .base_command()
            .map_err(|e| e.to_string())?
            .arg("-p")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        Ok(std::fs::read_to_string(self.claude_cli().join("engine-env")).unwrap())
    }
}

fn var<'a>(env: &'a str, name: &str) -> Option<&'a str> {
    env.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
}

#[test]
fn the_sandboxed_engine_gets_the_cli_access_token_alone_in_its_own_folder() {
    let Some(setup) = Setup::new("fake-access-1", Duration::from_secs(3600), false) else {
        return;
    };
    let env = setup.run().unwrap();
    assert_eq!(var(&env, "CLAUDE_CODE_OAUTH_TOKEN"), Some("fake-access-1"));
    let claude_cli = setup.claude_cli();
    assert_eq!(
        var(&env, "CLAUDE_CONFIG_DIR"),
        Some(claude_cli.to_str().unwrap())
    );
    assert!(!env.contains(REFRESH), "the refresh token never leaves");
    // Nothing of the CLI's login is copied, and nothing was renewed.
    assert!(!claude_cli.join(".credentials.json").exists());
    assert!(!home().join("renewals").exists());
}

#[test]
fn an_expiring_token_is_renewed_by_the_cli_on_the_host_then_used() {
    let Some(setup) = Setup::new("fake-access-old", Duration::from_secs(60), false) else {
        return;
    };
    let env = setup.run().unwrap();
    assert_eq!(
        var(&env, "CLAUDE_CODE_OAUTH_TOKEN"),
        Some("fake-access-renewed")
    );
    assert!(!env.contains(REFRESH));
    // Once, by the CLI in its own configuration: the real HOME, no CLAUDE_CONFIG_DIR.
    let renewals = std::fs::read_to_string(home().join("renewals")).unwrap();
    assert_eq!(
        renewals,
        format!(
            "HOME={} CLAUDE_CONFIG_DIR=unset\n",
            home().to_str().unwrap()
        )
    );
}

#[test]
fn a_token_the_cli_does_not_renew_is_refused_with_what_to_do() {
    let Some(setup) = Setup::new("fake-access-old", Duration::from_secs(600), true) else {
        return;
    };
    std::fs::write(home().join("renew-mode"), "none\n").unwrap();
    let error = setup.run().unwrap_err();
    assert!(error.contains(CLI_RENEW_FAILED), "{error}");
    assert!(error.contains("open Claude Code once"), "{error}");
    // Not even what the CLI wrote while it failed.
    assert!(!error.contains("fake-access") && !error.contains(REFRESH));
    assert!(!setup.claude_cli().join("engine-env").exists());
}

/// The renewal is decided on its exit status alone: a failure that printed something
/// and even rewrote the file is a failure; a silent success is a success.
#[test]
fn the_renewal_is_decided_on_its_exit_status_alone() {
    let Some(setup) = Setup::new("fake-access-old", Duration::from_secs(60), false) else {
        return;
    };
    std::fs::write(home().join("renew-mode"), "loud\n").unwrap();
    let error = setup.run().unwrap_err();
    assert!(error.contains(CLI_RENEW_FAILED), "{error}");
    assert!(
        !error.contains("Login method") && !error.contains("fake-access"),
        "{error}"
    );
    drop(setup);

    let Some(setup) = Setup::new("fake-access-old", Duration::from_secs(60), false) else {
        return;
    };
    std::fs::write(home().join("renew-mode"), "silent\n").unwrap();
    let env = setup.run().unwrap();
    assert_eq!(
        var(&env, "CLAUDE_CODE_OAUTH_TOKEN"),
        Some("fake-access-renewed")
    );
}

#[test]
fn the_access_token_is_masked_in_what_the_engine_writes_on_stderr() {
    let Some(setup) = Setup::new("fake-access-stderr", Duration::from_secs(3600), false) else {
        return;
    };
    let mut command = setup.config.base_command().unwrap();
    command.arg("crash");
    let mut process =
        orcharness_kernel_engine_claude::stream::ClaudeProcess::spawn(command).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let exit = loop {
        if let Some(exit) = process.exit() {
            break exit;
        }
        assert!(std::time::Instant::now() < deadline, "never ended");
        std::thread::sleep(Duration::from_millis(50));
    };
    let said = format!("{} {}", exit.stderr, process.stderr_tail());
    assert!(said.contains("boom"), "{said}");
    assert!(!said.contains("fake-access-stderr"), "{said}");
}

#[test]
fn the_default_account_without_a_login_runs_on_the_signed_in_cli() {
    let Some(setup) = Setup::new("fake-access-1", Duration::from_secs(3600), false) else {
        return;
    };
    let data = setup.dir.path().join("data");
    let mut config = ClaudeConfig::isolated(&data);
    config.program = setup.config.program.clone();
    config.sandbox = setup.config.sandbox.clone();
    config.request_timeout = setup.config.request_timeout;
    let engine = ClaudeEngine::connect(config.clone(), Duration::from_secs(5)).unwrap();
    assert_eq!(engine.account.email.as_deref(), Some("cli@example.test"));
    // Without a fallback (a home the user named) it never falls back either.
    let mut named = config.clone();
    named.cli_fallback = None;
    assert!(ClaudeEngine::connect(named, Duration::from_secs(5)).is_err());
    // A chosen account never falls back: signed out, it is refused.
    let work = orcharness_kernel_engine_claude::accounts::create(&data, "Travail").unwrap();
    let mut work = ClaudeConfig::for_account(&data, &AccountId::parse(&work.id).unwrap());
    work.program = config.program.clone();
    work.sandbox = config.sandbox.clone();
    assert!(work.on_cli_login().is_none());
    assert!(ClaudeEngine::connect(work, Duration::from_secs(5)).is_err());
}

/// The default account's own login always comes first, the CLI's signed in or not; with
/// neither signed in, the start is refused and says how to sign either in.
#[test]
fn the_default_account_keeps_its_own_login_and_nothing_signed_in_is_refused() {
    let Some(setup) = Setup::new("fake-access-1", Duration::from_secs(3600), false) else {
        return;
    };
    let data = setup.dir.path().join("data");
    let mut config = ClaudeConfig::isolated(&data);
    config.program = setup.config.program.clone();
    config.sandbox = setup.config.sandbox.clone();
    config.request_timeout = setup.config.request_timeout;
    std::fs::write(home().join("cli-signed-out"), "").unwrap();
    let refused = match ClaudeEngine::connect(config.clone(), Duration::from_secs(5)) {
        Ok(_) => panic!("started with nothing signed in"),
        Err(error) => error.0,
    };
    assert!(
        refused.contains("no Claude account signed in") && refused.contains("claude auth login"),
        "{refused}"
    );
    std::fs::remove_file(home().join("cli-signed-out")).unwrap();
    std::fs::create_dir_all(&config.config_dir).unwrap();
    std::fs::write(config.config_dir.join("signed-in"), "").unwrap();
    let engine = ClaudeEngine::connect(config, Duration::from_secs(5)).unwrap();
    assert_eq!(engine.account.email.as_deref(), Some("own@example.test"));
}

/// A fake Claude Code that converses (`tests/fake_claude.py`): signed in as the CLI on the
/// host; started with `fake-access-revoked`, its turn fails as Claude Code reports a revoked
/// token (`authentication_failed`), with any other token it answers. Each start records its
/// token in `claude-cli/tokens`. `auth status --text` is the CLI's renewal: recorded in
/// `$HOME/renewals`, it fails when `$HOME/renew-mode` says `none`, else writes the token
/// `fake-access-current`. The Python script sits in `claude-cli`, which the sandbox opens: it
/// hides the repository and the rest of `dir`.
fn conversing(dir: &Path, claude_cli: &Path, python: &Path) -> PathBuf {
    let renewed = credentials("fake-access-current", Duration::from_secs(8 * 3600), false);
    let path = dir.join("claude-conversing");
    std::fs::create_dir_all(claude_cli).unwrap();
    let fake = claude_cli.join("fake_claude.py");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_claude.py"),
        &fake,
    )
    .unwrap();
    let script = format!(
        r#"#!/bin/sh
case "$1 $2 $3" in
"auth status --json")
  echo '{{"loggedIn": true, "authMethod": "claude.ai", "email": "cli@example.test", "subscriptionType": "max"}}' ;;
"auth status --text")
  echo renewal >> "$HOME/renewals"
  mode=; [ -e "$HOME/renew-mode" ] && read -r mode < "$HOME/renew-mode"
  [ "$mode" = none ] && exit 1
  echo '{renewed}' > "$HOME/.claude/.credentials.json" ;;
*)
  echo "$CLAUDE_CODE_OAUTH_TOKEN" >> "$CLAUDE_CONFIG_DIR/tokens"
  turn=text; [ "$CLAUDE_CODE_OAUTH_TOKEN" = fake-access-revoked ] && turn=auth
  FAKE_TURN=$turn FAKE_LOG="$CLAUDE_CONFIG_DIR/fake.log" FAKE_CLAUDE_VERSION={version} \
    exec {python} {fake} "$@" ;;
esac
"#,
        version = orcharness_kernel_engine_claude::CLAUDE_VERSION,
        python = python.display(),
        fake = fake.display(),
    );
    executable_fixture::write(&path, script, 0o755);
    path
}

/// The bug of 08/12/2026: the CLI renewed its login on the machine while Claude Code ran on
/// the former access token, which the renewal revoked. The turn refused on it says so, not
/// "no Claude account signed in", and only reads the CLI's file: no renewal while a result is
/// handled. The host's check after it (`exited`, asked twice) renews the token about to expire
/// once and stops the process as a cap; the restarted engine runs on the current token. A
/// renewal that failed is tried once for the two checks of a message, restarts nothing onto an
/// expiring token, is tried again by the next message, and is what a turn refused after it
/// reports until the CLI renews. A token the CLI renewed meanwhile stops the process before
/// any turn.
#[test]
fn a_token_the_cli_renewed_while_claude_ran_restarts_it_on_the_current_one() {
    use orcharness_kernel_core::engine::Engine;
    let Some(mut setup) = Setup::new("fake-access-revoked", Duration::from_secs(3600), false)
    else {
        return;
    };
    let Some(python) = orcharness_kernel_python::find_python() else {
        orcharness_kernel_sandbox::testing::skip(
            "the fake CLI is a Python 3 script, not found here",
        );
        return;
    };
    setup.config.program = vec![conversing(setup.dir.path(), &setup.claude_cli(), &python).into()];
    let cwd = setup.dir.path().to_path_buf();
    let turn = |engine: &mut ClaudeEngine| -> Result<(), String> {
        use orcharness_kernel_core::engine::EngineStep;
        engine.start_turn("Hello").map_err(|e| e.0)?;
        loop {
            match engine.next(None) {
                Ok(EngineStep::Done) => return Ok(()),
                Ok(_) => continue,
                Err(error) => return Err(error.0),
            }
        }
    };
    let file = home().join(".claude/.credentials.json");
    let renewals = || {
        std::fs::read_to_string(home().join("renewals"))
            .unwrap_or_default()
            .lines()
            .count()
    };

    let mut engine = ClaudeEngine::connect(setup.config.clone(), Duration::from_secs(10)).unwrap();
    engine.set_cwd(cwd.clone());
    engine.warm().unwrap();
    // Another Claude Code renews the CLI's login: the token the process holds is revoked, and
    // the new one is already about to expire.
    std::fs::write(
        &file,
        credentials("fake-access-expiring", Duration::from_secs(60), false),
    )
    .unwrap();
    let error = turn(&mut engine).unwrap_err();
    assert!(
        error.contains("renewed") && !error.contains("no Claude account"),
        "{error}"
    );
    assert!(
        !error.contains("fake-access") && !error.contains("next message"),
        "{error}"
    );
    assert_eq!(renewals(), 0, "the failed turn only read the file");
    let exit = engine.exited().expect("stopped");
    assert!(exit.cap, "{exit:?}");
    assert_eq!(engine.exited(), Some(exit));
    assert_eq!(renewals(), 1, "renewed once, between turns");

    // The host's restart: a new engine, on the current token, whose turn completes.
    let mut engine = ClaudeEngine::connect(setup.config.clone(), Duration::from_secs(10)).unwrap();
    engine.set_cwd(cwd.clone());
    turn(&mut engine).unwrap();
    assert_eq!(engine.exited(), None);
    let tokens = std::fs::read_to_string(setup.claude_cli().join("tokens")).unwrap();
    assert_eq!(tokens, "fake-access-revoked\nfake-access-current\n");

    // Another token, itself about to expire, that the CLI does not renew: the two checks of a
    // message try once, and nothing restarts onto it (the restart would try again).
    std::fs::write(
        &file,
        credentials("fake-access-expiring", Duration::from_secs(60), false),
    )
    .unwrap();
    std::fs::write(home().join("renew-mode"), "none\n").unwrap();
    let checked_at = Instant::now();
    assert_eq!(engine.exited_with_clock(|| checked_at), None);
    assert_eq!(
        engine.exited_with_clock(|| checked_at + Duration::from_secs(4)),
        None
    );
    assert_eq!(renewals(), 2);
    // The next message, past `RENEWAL_RETRY` (5 s), tries again; the CLI renews now, back
    // to the token the process holds.
    std::fs::remove_file(home().join("renew-mode")).unwrap();
    assert_eq!(
        engine.exited_with_clock(|| checked_at + Duration::from_secs(5)),
        None
    );
    assert_eq!(renewals(), 3);
    // Renewed by the CLI meanwhile: stopped before the next turn, without a renewal.
    std::fs::write(
        &file,
        credentials("fake-access-later", Duration::from_secs(8 * 3600), false),
    )
    .unwrap();
    assert!(engine.exited().expect("stopped before the turn").cap);
    assert_eq!(renewals(), 3);

    // The same token, unchanged and about to expire, that the CLI does not renew: the turn
    // refused on it reports that renewal's failure, without trying it again, never as
    // signed out.
    std::fs::write(
        &file,
        credentials("fake-access-revoked", Duration::from_secs(3600), false),
    )
    .unwrap();
    let mut engine = ClaudeEngine::connect(setup.config.clone(), Duration::from_secs(10)).unwrap();
    engine.set_cwd(cwd);
    engine.warm().unwrap();
    std::fs::write(
        &file,
        credentials("fake-access-revoked", Duration::from_secs(60), false),
    )
    .unwrap();
    std::fs::write(home().join("renew-mode"), "none\n").unwrap();
    assert_eq!(engine.exited(), None);
    assert_eq!(renewals(), 4);
    let error = turn(&mut engine).unwrap_err();
    assert!(
        error.contains(CLI_RENEW_FAILED) && !error.contains("no longer signed in"),
        "{error}"
    );
    assert_eq!(renewals(), 4);
    // The CLI renews it since: the failure kept no longer holds, the next refused turn says
    // the token it ran on was replaced, still without a renewal.
    std::fs::write(
        &file,
        credentials("fake-access-later", Duration::from_secs(8 * 3600), false),
    )
    .unwrap();
    let error = turn(&mut engine).unwrap_err();
    assert!(
        error.contains("renewed") && !error.contains(CLI_RENEW_FAILED),
        "{error}"
    );
    assert_eq!(renewals(), 4);
}

/// The CLI's credentials with the scopes given (`None`: an entry without the field).
fn credentials_with_scopes(access: &str, scopes: Option<&str>) -> String {
    let at = now_ms() + 3_600_000;
    let scopes = scopes.map_or(String::new(), |s| format!(r#","scopes":{s}"#));
    format!(
        r#"{{"claudeAiOauth":{{"accessToken":"{access}","refreshToken":"{REFRESH}","expiresAt":{at}{scopes}}}}}"#
    )
}

const SCOPES: &str = r#"["user:inference","user:profile"]"#;

/// Refusal fallback on, the token alone also carries its login's real scopes, so that
/// Claude Code arms the same fallback model as the CLI on its own login: through `claude
/// -p`, and through the SDK bridge's command, which hands its environment on to Claude Code.
#[test]
fn with_the_refusal_fallback_the_token_carries_its_login_s_scopes_on_both_transports() {
    for bridge in [false, true] {
        let Some(mut setup) = Setup::new("fake-access-1", Duration::from_secs(3600), false) else {
            return;
        };
        std::fs::write(
            home().join(".claude/.credentials.json"),
            credentials_with_scopes("fake-access-1", Some(SCOPES)),
        )
        .unwrap();
        setup.config.refusal_fallback = true;
        let env = if bridge {
            // The fake stands for the bridge: it records what the bridge would pass on.
            setup.config.mode = Mode::Orcharness;
            setup.config.sdk_bridge = Some(setup.config.program[0].clone().into());
            let cwd = setup.dir.path().to_path_buf();
            let output = setup
                .config
                .agent_command(&cwd, Duration::from_secs(10))
                .unwrap()
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            std::fs::read_to_string(setup.claude_cli().join("engine-env")).unwrap()
        } else {
            setup.run().unwrap()
        };
        assert_eq!(
            var(&env, "CLAUDE_CODE_OAUTH_SCOPES"),
            Some("user:inference user:profile"),
            "bridge: {bridge}"
        );
        assert_eq!(var(&env, "CLAUDE_CODE_OAUTH_TOKEN"), Some("fake-access-1"));
    }
}

/// Fallback off, or a login entry without scopes: no scopes are passed, as before.
#[test]
fn without_the_fallback_or_without_scopes_no_scopes_are_passed() {
    for (fallback, scopes) in [(false, Some(SCOPES)), (true, None)] {
        let Some(mut setup) = Setup::new("fake-access-1", Duration::from_secs(3600), false) else {
            return;
        };
        std::fs::write(
            home().join(".claude/.credentials.json"),
            credentials_with_scopes("fake-access-1", scopes),
        )
        .unwrap();
        setup.config.refusal_fallback = fallback;
        let env = setup.run().unwrap();
        assert_eq!(
            var(&env, "CLAUDE_CODE_OAUTH_SCOPES"),
            None,
            "{fallback} {scopes:?}"
        );
        assert_eq!(var(&env, "CLAUDE_CODE_OAUTH_TOKEN"), Some("fake-access-1"));
    }
}

/// 09/12/2026 (orcharness#204): on the token alone Claude Code ran Sonnet 5.5 by
/// default, the CLI on its own Max login Opus 5.5. The login's plan and tier go with the
/// token, on both transports; a value that is not a plain word does not.
#[test]
fn the_token_carries_its_login_s_plan_and_tier_on_both_transports() {
    for bridge in [false, true] {
        let Some(mut setup) = Setup::new("fake-access-1", Duration::from_secs(3600), false) else {
            return;
        };
        let at = now_ms() + 3_600_000;
        std::fs::write(
            home().join(".claude/.credentials.json"),
            format!(
                r#"{{"claudeAiOauth":{{"accessToken":"fake-access-1","refreshToken":"{REFRESH}","expiresAt":{at},"subscriptionType":"max","rateLimitTier":"default_claude_max_20x"}}}}"#
            ),
        )
        .unwrap();
        let env = if bridge {
            setup.config.mode = Mode::Orcharness;
            setup.config.sdk_bridge = Some(setup.config.program[0].clone().into());
            let cwd = setup.dir.path().to_path_buf();
            let output = setup
                .config
                .agent_command(&cwd, Duration::from_secs(10))
                .unwrap()
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            std::fs::read_to_string(setup.claude_cli().join("engine-env")).unwrap()
        } else {
            setup.run().unwrap()
        };
        assert_eq!(
            var(&env, "CLAUDE_CODE_SUBSCRIPTION_TYPE"),
            Some("max"),
            "bridge: {bridge}"
        );
        assert_eq!(
            var(&env, "CLAUDE_CODE_RATE_LIMIT_TIER"),
            Some("default_claude_max_20x"),
            "bridge: {bridge}"
        );
    }
    let Some(setup) = Setup::new("fake-access-1", Duration::from_secs(3600), false) else {
        return;
    };
    let at = now_ms() + 3_600_000;
    std::fs::write(
        home().join(".claude/.credentials.json"),
        format!(
            r#"{{"claudeAiOauth":{{"accessToken":"fake-access-1","refreshToken":"{REFRESH}","expiresAt":{at},"subscriptionType":"max plan","rateLimitTier":""}}}}"#
        ),
    )
    .unwrap();
    let env = setup.run().unwrap();
    assert_eq!(var(&env, "CLAUDE_CODE_SUBSCRIPTION_TYPE"), None);
    assert_eq!(var(&env, "CLAUDE_CODE_RATE_LIMIT_TIER"), None);
}
