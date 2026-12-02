//! `termorcharness login` on Linux, with fake Claude Code and Codex and a fake HOME: an
//! existing CLI login is detected before any sign-in is offered, and Claude's own
//! sign-in runs outside the engine sandbox (inside it the launcher's process group is
//! not the terminal's: `claude auth login` was stopped by SIGTTOU, silently). No token
//! here is real.
#![cfg(target_os = "linux")]
#[path = "support/executable.rs"]
mod executable_fixture;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use termorcharness::sandbox::testing;

/// Whether the CLI can start engines here (its `login` requires the sandbox).
fn sandbox_or_skip() -> bool {
    let launcher = Path::new(env!("CARGO_BIN_EXE_termorcharness"))
        .with_file_name("termorcharness-sandbox-launch");
    if !launcher.is_file() {
        testing::skip("termorcharness-sandbox-launch absent à côté du binaire");
        return false;
    }
    std::env::set_var("TERMORCHARNESS_SANDBOX_LAUNCHER", launcher);
    testing::backend_or_skip().is_some()
}

struct Machine {
    dir: tempfile::TempDir,
}

impl Machine {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("home/.codex")).unwrap();
        Self { dir }
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    /// A fake Claude Code: the CLI's configuration (no `CLAUDE_CONFIG_DIR`) is signed in
    /// when `$HOME/cli-signed-in` exists, an isolated folder once its own sign-in ran.
    /// `auth login` writes `login-ran` into the fake HOME by its absolute path, out of
    /// the engine sandbox's reach, then signs its folder in.
    fn claude(&self) -> PathBuf {
        let path = self.dir.path().join("claude");
        let script = format!(
            r#"#!/bin/sh
case "$1 $2" in
"auth status")
  if [ -z "$CLAUDE_CONFIG_DIR" ] && [ -e "$HOME/cli-signed-in" ] || [ -e "$CLAUDE_CONFIG_DIR/signed-in" ]; then
    echo '{{"loggedIn": true, "authMethod": "claude.ai", "email": "cli@example.test", "subscriptionType": "max"}}'
  else
    echo '{{"loggedIn": false, "authMethod": "none"}}'; exit 1
  fi ;;
"auth login")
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

    fn login(&self, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let output = Command::new(env!("CARGO_BIN_EXE_termorcharness"))
            .arg("--data")
            .arg(self.dir.path().join("data"))
            .arg("login")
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
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_signed_in_claude_code_is_used_and_no_sign_in_is_offered() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    std::fs::write(machine.home().join("cli-signed-in"), "").unwrap();
    let claude = machine.claude();
    let out = machine.login(
        &["--engine", "claude"],
        &[("TERMORCHARNESS_CLAUDE", &claude)],
    );
    assert!(
        stdout(&out).contains("Déjà connecté via Claude Code (cli@example.test · max)"),
        "{out:?}"
    );
    assert!(!machine.home().join("login-ran").exists());
}

#[test]
fn claude_code_signs_in_outside_the_engine_sandbox() {
    if !sandbox_or_skip() {
        return;
    }
    let machine = Machine::new();
    let claude = machine.claude();
    let out = machine.login(
        &["--engine", "claude"],
        &[("TERMORCHARNESS_CLAUDE", &claude)],
    );
    assert_eq!(
        std::fs::read_to_string(machine.home().join("login-ran")).unwrap(),
        "outside\n",
        "{out:?}"
    );
    let text = stdout(&out);
    assert!(
        text.contains("https://claude.ai/oauth/authorize?fake"),
        "{text}"
    );
    assert!(text.contains("Connecté à Claude"), "{text}");
}

#[test]
fn a_chatgpt_login_of_the_codex_cli_is_used_and_no_sign_in_is_offered() {
    if !sandbox_or_skip() {
        return;
    }
    let Some(python) = termorcharness::kernel::find_python() else {
        testing::skip("le faux app-server est un script Python 3, introuvable ici");
        return;
    };
    let machine = Machine::new();
    std::fs::write(
        machine.home().join(".codex/auth.json"),
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"fake-access","refresh_token":"fake-refresh","account_id":"acct-fake"}}"#,
    )
    .unwrap();
    let codex = machine.dir.path().join("codex");
    executable_fixture::write(
        &codex,
        format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo 'codex-cli {version}'; exit 0; }}\nexec '{python}' '{fake}' \"$@\"\n",
            version = termorcharness::codex::CODEX_VERSION,
            python = python.display(),
            fake = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/crates/termorcharness-engine-codex/tests/fake_app_server.py"
            ),
        ),
        0o755,
    );
    let log = machine.dir.path().join("fake.log");
    let out = machine.login(&[], &[("TERMORCHARNESS_CODEX", &codex), ("FAKE_LOG", &log)]);
    let text = stdout(&out);
    assert!(
        text.contains("Déjà connecté à ChatGPT via le CLI Codex"),
        "{text}"
    );
    let log = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(!log.contains("account/login/start"), "{log}");
    // termorcharness's own home was asked, without the CLI's token.
    assert!(!log.contains("fake-access"), "{log}");
}
