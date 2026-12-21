//! `orcharness-kernel login` on Linux, with fake Claude Code and Codex and a fake HOME: an
//! existing CLI login is detected, as a start would use it, before any sign-in is offered;
//! only Claude's own `auth login` runs outside the engine sandbox (inside it the
//! launcher's process group is not the terminal's: it was stopped by SIGTTOU, silently),
//! its status reads and Codex's app-server stay in it. No token here is real.
#![cfg(target_os = "linux")]
#[path = "support/executable.rs"]
mod executable_fixture;

use orcharness_kernel::sandbox::testing;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Whether the CLI can start engines here (its `login` requires the sandbox).
fn sandbox_or_skip() -> bool {
    let launcher = Path::new(env!("CARGO_BIN_EXE_orcharness-kernel"))
        .with_file_name("orcharness-kernel-sandbox-launch");
    if !launcher.is_file() {
        testing::skip("orcharness-kernel-sandbox-launch missing next to the binary");
        return false;
    }
    std::env::set_var("ORCHARNESS_KERNEL_SANDBOX_LAUNCHER", launcher);
    testing::backend_or_skip().is_some()
}

struct Machine {
    dir: tempfile::TempDir,
}

const FAKE_TOKEN: &str = "fake-access-cli";

impl Machine {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("home/.codex")).unwrap();
        std::fs::create_dir_all(dir.path().join("home/.claude")).unwrap();
        Self { dir }
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    /// The CLI's Claude Code signed in, its access token expiring in `minutes`.
    fn claude_cli_signed_in(&self, minutes: i64) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        std::fs::write(self.home().join("cli-signed-in"), "").unwrap();
        std::fs::write(
            self.home().join(".claude/.credentials.json"),
            format!(
                r#"{{"claudeAiOauth":{{"accessToken":"{FAKE_TOKEN}","refreshToken":"fake-refresh","expiresAt":{}}}}}"#,
                now + minutes * 60_000
            ),
        )
        .unwrap();
    }

    /// Whether the fake wrote `name` into the fake HOME by its absolute path: out of the
    /// engine sandbox's reach, so only a program run outside it could.
    fn outside(&self, name: &str) -> bool {
        self.home().join(name).exists()
    }

    /// A fake Claude Code: the CLI's configuration (no `CLAUDE_CONFIG_DIR`) is signed in
    /// when `$HOME/cli-signed-in` exists, an isolated folder once its own sign-in ran. A
    /// status read of an isolated folder notes `status-outside`, `auth login` notes
    /// `login-ran`, both by absolute path; `auth status --text` (the CLI's renewal) fails.
    fn claude(&self) -> PathBuf {
        let path = self.dir.path().join("claude");
        let script = format!(
            r#"#!/bin/sh
case "$1 $2 $3" in
"auth status --text") exit 1 ;;
"auth status --json")
  [ -n "$CLAUDE_CONFIG_DIR" ] && echo x >> '{home}/status-outside' 2>/dev/null
  if [ -z "$CLAUDE_CONFIG_DIR" ] && [ -e "$HOME/cli-signed-in" ] || [ -e "$CLAUDE_CONFIG_DIR/signed-in" ]; then
    echo '{{"loggedIn": true, "authMethod": "claude.ai", "email": "cli@example.test", "subscriptionType": "max"}}'
  else
    echo '{{"loggedIn": false, "authMethod": "none"}}'; exit 1
  fi ;;
"auth login --claudeai")
  echo outside > '{home}/login-ran'
  echo "Opening browser to sign in..."
  echo "https://claude.ai/oauth/authorize?fake"
  : > "$CLAUDE_CONFIG_DIR/signed-in" ;;
esac
"#,
            home = self.home().display()
        );
        executable_fixture::write(&path, script, 0o755);
        path
    }

    fn run(&self, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let output = Command::new(env!("CARGO_BIN_EXE_orcharness-kernel"))
            .arg("--data")
            .arg(self.dir.path().join("data"))
            .args(args)
            .env("HOME", self.home())
            .env("CODEX_HOME", self.home().join(".codex"))
            .env("NO_COLOR", "1")
            .envs(env.iter().map(|(k, v)| (*k, *v)))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output
    }

    fn login_claude(&self, extra: &[&str]) -> String {
        let claude = self.claude();
        let mut args = vec!["login", "--engine", "claude"];
        args.extend_from_slice(extra);
        stdout(&self.run(&args, &[("ORCHARNESS_KERNEL_CLAUDE", &claude)]))
    }
}

fn stdout(output: &Output) -> String {
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(!text.contains(FAKE_TOKEN), "{text}");
    text
}

#[test]
fn a_signed_in_claude_code_is_used_and_no_sign_in_is_offered() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    machine.claude_cli_signed_in(60);
    let text = machine.login_claude(&[]);
    assert!(
        text.contains("Already logged in through Claude Code (cli@example.test · max)"),
        "{text}"
    );
    assert!(!machine.outside("login-ran"));
    assert!(
        !machine.outside("status-outside"),
        "status read in the sandbox"
    );
}

#[test]
fn an_expired_claude_code_login_is_not_announced_and_a_sign_in_follows() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    machine.claude_cli_signed_in(-10);
    let text = machine.login_claude(&[]);
    assert!(
        text.contains("Claude Code's login cannot be used"),
        "{text}"
    );
    assert!(text.contains("open Claude Code once"), "{text}");
    assert!(!text.contains("Already logged in"), "{text}");
    assert!(machine.outside("login-ran"));
}

/// `login --account default` signs orcharness's own account in even while the Claude
/// Code login would serve, as Codex's does; a run on that account still borrows the CLI's
/// login while it has none of its own (`Options::claude`).
#[test]
fn a_named_default_account_signs_claude_in_beside_the_claude_code_login() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    machine.claude_cli_signed_in(60);
    let text = machine.login_claude(&["--account", "default"]);
    assert!(
        !text.contains("Already logged in through Claude Code"),
        "{text}"
    );
    assert!(text.contains("Logged in to Claude"), "{text}");
    assert!(machine.outside("login-ran"));
}

#[test]
fn claude_code_signs_in_outside_the_engine_sandbox_and_reads_its_status_inside() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    let text = machine.login_claude(&[]);
    assert_eq!(
        std::fs::read_to_string(machine.home().join("login-ran")).unwrap(),
        "outside\n",
        "{text}"
    );
    assert!(
        text.contains("https://claude.ai/oauth/authorize?fake"),
        "{text}"
    );
    assert!(text.contains("Logged in to Claude"), "{text}");
    assert!(
        !machine.outside("status-outside"),
        "status read in the sandbox"
    );
}

/// A fake Codex in one file, the program's own (the sandbox reads it, never the
/// checkout): it answers `--version` (read on the host) and notes, by absolute path, any
/// start outside the sandbox. `None` (test skipped) without Python.
fn fake_codex(machine: &Machine) -> Option<PathBuf> {
    let Some(python) = orcharness_kernel::kernel::find_python() else {
        testing::skip("the fake app-server is a Python 3 script, not found here");
        return None;
    };
    let codex = machine.dir.path().join("codex");
    let fake = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../engine-codex/tests/fake_app_server.py"
    ))
    .unwrap();
    executable_fixture::write(
        &codex,
        format!(
            "#!{python}\nimport sys\nif sys.argv[1:2] == ['--version']:\n    print('codex-cli {version}')\n    sys.exit(0)\ntry:\n    open('{home}/codex-outside', 'a').close()\nexcept OSError:\n    pass\n{fake}",
            python = python.display(),
            version = orcharness_kernel::codex::CODEX_VERSION,
            home = machine.home().display(),
        ),
        0o755,
    );
    Some(codex)
}

const CLI_CHATGPT: &str = r#"{"auth_mode":"chatgpt","tokens":{"access_token":"fake-access","refresh_token":"fake-refresh","account_id":"acct-fake"}}"#;

impl Machine {
    /// `orcharness-kernel login` on the fake Codex, `signed_in` as `FAKE_SIGNED_IN`; its
    /// output and the fake's log.
    fn login_codex(&self, codex: &Path, signed_in: &str, extra: &[&str]) -> (String, String) {
        let log = self.dir.path().join("data/codex-home/fake.log");
        let output = Command::new(env!("CARGO_BIN_EXE_orcharness-kernel"))
            .arg("--data")
            .arg(self.dir.path().join("data"))
            .arg("login")
            .args(extra)
            .env("HOME", self.home())
            .env("CODEX_HOME", self.home().join(".codex"))
            .env("NO_COLOR", "1")
            .env("ORCHARNESS_KERNEL_CODEX", codex)
            .env("FAKE_LOG", &log)
            .env("FAKE_SIGNED_IN", signed_in)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        (
            stdout(&output),
            std::fs::read_to_string(&log).unwrap_or_default(),
        )
    }
}

#[test]
fn a_chatgpt_login_of_the_codex_cli_is_used_from_a_sandboxed_app_server() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    let Some(codex) = fake_codex(&machine) else {
        return;
    };
    std::fs::write(machine.home().join(".codex/auth.json"), CLI_CHATGPT).unwrap();
    let (text, log) = machine.login_codex(&codex, "0", &[]);
    assert!(
        text.contains("Already logged in to ChatGPT through the Codex CLI"),
        "{text}"
    );
    assert!(
        !machine.outside("codex-outside"),
        "app-server in the sandbox"
    );
    assert!(log.contains("account/read"), "the fake answered: {log}");
    assert!(!log.contains("account/login/start"), "{log}");
    // orcharness's own home was asked, without the CLI's token.
    assert!(!log.contains("fake-access"), "{log}");
}

/// The managed account named: signed in even while the CLI's login would serve (that
/// login may be another identity, say after the keyring moved to a file on Linux).
#[test]
fn a_named_default_account_signs_chatgpt_in_beside_the_codex_cli_login() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    let Some(codex) = fake_codex(&machine) else {
        return;
    };
    std::fs::write(machine.home().join(".codex/auth.json"), CLI_CHATGPT).unwrap();
    let (text, log) = machine.login_codex(&codex, "0", &["--account", "default"]);
    assert!(!text.contains("through the Codex CLI"), "{text}");
    assert!(text.contains("Logged in to ChatGPT"), "{text}");
    assert!(log.contains("account/login/start"), "{log}");
    assert!(!log.contains("fake-access"), "{log}");
}

/// The managed account named with another home is refused: that home may be the CLI's,
/// signed in as someone else, and would be reported instead of the managed account.
#[test]
fn a_named_account_never_goes_with_another_codex_home() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    let output = Command::new(env!("CARGO_BIN_EXE_orcharness-kernel"))
        .arg("--data")
        .arg(machine.dir.path().join("data"))
        .args(["login", "--account", "default", "--codex-home"])
        .arg(machine.home().join(".codex"))
        .env("HOME", machine.home())
        .env("CODEX_HOME", machine.home().join(".codex"))
        // Never the machine's Codex, whatever happens.
        .env(
            "ORCHARNESS_KERNEL_CODEX",
            machine.dir.path().join("absent-codex"),
        )
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("--codex-home and --account exclude each other"),
        "{error}"
    );
}

/// `logout` checks the account named as `login` does, before any profile is chosen:
/// naming the managed account with another home never signs that home out.
#[test]
fn logout_never_takes_a_named_account_to_another_codex_home() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    let output = Command::new(env!("CARGO_BIN_EXE_orcharness-kernel"))
        .arg("--data")
        .arg(machine.dir.path().join("data"))
        .args(["logout", "--account", "default", "--codex-home"])
        .arg(machine.home().join(".codex"))
        .env("HOME", machine.home())
        .env("CODEX_HOME", machine.home().join(".codex"))
        // Never the machine's Codex, whatever happens.
        .env(
            "ORCHARNESS_KERNEL_CODEX",
            machine.dir.path().join("absent-codex"),
        )
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("--codex-home and --account exclude each other"),
        "{error}"
    );
}

/// A `codex-home` with an API key runs on it, as a start decides: the CLI's ChatGPT
/// login is never announced nor borrowed, and ChatGPT's own sign-in is offered.
#[test]
fn a_codex_home_with_an_api_key_never_announces_the_cli_login() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    let Some(codex) = fake_codex(&machine) else {
        return;
    };
    std::fs::write(machine.home().join(".codex/auth.json"), CLI_CHATGPT).unwrap();
    let (text, log) = machine.login_codex(&codex, "apikey", &[]);
    assert!(!text.contains("through the Codex CLI"), "{text}");
    assert!(
        !log.contains("chatgptAuthTokens") && !log.contains("fake-access"),
        "{log}"
    );
}

/// On Linux ChatGPT signs in by device code, app-server staying in the sandbox: the
/// browser could never reach its localhost there.
#[test]
fn chatgpt_signs_in_by_device_code_from_a_sandboxed_app_server() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    let Some(codex) = fake_codex(&machine) else {
        return;
    };
    let (text, log) = machine.login_codex(&codex, "0", &[]);
    assert!(
        text.contains("https://auth.openai.com/codex/device") && text.contains("FAKE-CODE"),
        "{text}"
    );
    assert!(text.contains("Logged in to ChatGPT"), "{text}");
    assert!(log.contains("chatgptDeviceCode"), "{log}");
    assert!(
        !machine.outside("codex-outside"),
        "app-server in the sandbox"
    );
}

/// Bench binary: an engine diagnostic or an error that carries the bench's ChatGPT token
/// reaches the command's output (`orcharness.txt` in a trial) masked, never in clear,
/// and the token's file is gone.
#[cfg(feature = "tbench")]
#[test]
fn the_bench_output_never_shows_the_given_chatgpt_token() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    let Some(codex) = fake_codex(&machine) else {
        return;
    };
    let token = "eyJhbGciOiJub25lIn0.eyJleHAiOjk5OTk5OTk5OTl9.FAKEFAKE";
    let login = machine.dir.path().join("login.json");
    std::fs::write(
        &login,
        format!(r#"{{"access_token":"{token}","account_id":"acct-fake"}}"#),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_orcharness-kernel"))
        .arg("--data")
        .arg(machine.dir.path().join("data"))
        .args(["status", "--codex-login-file"])
        .arg(&login)
        .env("HOME", machine.home())
        .env("NO_COLOR", "1")
        .env("ORCHARNESS_KERNEL_CODEX", &codex)
        .env(
            "FAKE_LOG",
            machine.dir.path().join("data/codex-home/fake.log"),
        )
        .env("FAKE_SIGNED_IN", "0")
        .env("FAKE_ECHO_LOGIN", "1")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!login.exists());
    let log = std::fs::read_to_string(machine.dir.path().join("data/codex-home/fake.log"))
        .unwrap_or_default();
    assert!(
        log.contains(token),
        "the simulated server received the login"
    );
    assert!(
        !text.contains(token),
        "the command exposed the test credential"
    );
    // The Codex adapter masks this rejection before the CLI's output filter runs.
    assert!(text.contains("invalid token [redacted]"));
}
