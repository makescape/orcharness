//! What termorcharness does for an agent outside its sessions, when its entry of [`crate::AGENTS`]
//! says how: install its pinned release, read its version, and the connections of its
//! providers (list, sign in from a terminal, sign out). Every command runs with the
//! agent's own environment, the one of its sessions ([`AcpConfig::side_command`]): its
//! folders in the data directory, never the user's, and no variable of an engine or of
//! termorcharness. The provider key is typed in the agent's own terminal prompt.
use crate::AcpConfig;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A command of the agent outside a session (`--version`, `auth list`…) that does not end
/// in this time is killed.
const SIDE_TIMEOUT: Duration = Duration::from_secs(30);

/// What an agent's entry says about its program and its logins.
#[derive(Debug)]
pub struct AgentSetup {
    /// Its name along the PATH, where the app looks for the machine's own program.
    pub command: &'static str,
    /// The variable that names its program first (tests, contract, several versions).
    pub program_env: &'static str,
    /// Its official package for this machine at the validated version, if it has one.
    pub release: fn() -> Option<Release>,
    /// Prints its version, the last word of the output (`opencode v2.2.6`).
    pub version_args: &'static [&'static str],
    pub auth: AgentAuth,
}

/// The commands of its providers' connections.
#[derive(Debug)]
pub struct AgentAuth {
    /// Lists the connections, without any secret, in the shape [`AgentAuth::parse`] reads.
    pub list: &'static [&'static str],
    pub parse: fn(&[u8]) -> Result<Vec<AuthProvider>, String>,
    /// Signs a provider in, interactively: it runs in a terminal, never under termorcharness.
    pub login: &'static [&'static str],
    /// Signs one connection out, non-interactively: (provider, credential) → arguments.
    pub logout: fn(&str, &str) -> Vec<String>,
    /// The providers it reaches without a connection, declared in its configuration (a
    /// local model, Ollama…). `None`: it has no such thing.
    pub configured: Option<ConfiguredProviders>,
}

/// Providers of an agent's own configuration, which no login lists.
#[derive(Debug)]
pub struct ConfiguredProviders {
    /// Lists what it can reach, in the shape `parse` reads.
    pub list: &'static [&'static str],
    /// The ids of the providers it reaches without a connection.
    pub parse: fn(&[u8]) -> Vec<String>,
    /// Where they are declared, under the agent's folder of the data directory.
    pub file: &'static str,
}

/// How a release is packed: a single entry, its program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Archive {
    TarGz,
    Zip,
}

/// The official package of an agent's validated version, for one machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The agent's id: its folder under `runtime/` of the data directory.
    pub agent: &'static str,
    /// `<version>-<target>`, like Codex's copy.
    pub name: String,
    pub url: String,
    /// As the release publishes it (`SHA256SUMS`).
    pub sha256: &'static str,
    pub archive: Archive,
    /// The archive's only entry, its program, kept under this name.
    pub binary: &'static str,
}

impl Release {
    /// Where termorcharness keeps it: the engine sandbox can read the data directory.
    pub fn dir(&self, data_dir: &Path) -> PathBuf {
        data_dir.join("runtime").join(self.agent).join(&self.name)
    }

    pub fn program(&self, data_dir: &Path) -> PathBuf {
        self.dir(data_dir).join(self.binary)
    }
}

/// The copy termorcharness installed, if it is there.
pub fn installed(setup: Option<&AgentSetup>, data_dir: &Path) -> Option<PathBuf> {
    let program = (setup?.release)()?.program(data_dir);
    program.is_file().then_some(program)
}

/// The program of an agent: the one a test or the user names (`TERMORCHARNESS_<AGENT>`), else the
/// copy termorcharness installed, else the one along the PATH, whose version `initialize` checks.
pub fn resolve(
    named: Option<OsString>,
    installed: Option<PathBuf>,
    on_path: impl FnOnce() -> OsString,
) -> OsString {
    named
        .filter(|name| !name.is_empty())
        .or_else(|| installed.map(PathBuf::into_os_string))
        .unwrap_or_else(on_path)
}

/// A provider the agent can reach, and its saved connections (never their secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthProvider {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub connections: Vec<AuthConnection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthConnection {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    /// How it was made: a key, a device code…
    #[serde(default)]
    pub method: Option<String>,
    /// `credential`, or another kind of the agent's.
    #[serde(default, alias = "type")]
    pub kind: Option<String>,
}

/// An id the window hands back to a command: a value, never an option nor a path out.
pub fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:@+-".contains(c))
}

/// The script a terminal runs to sign a provider in, and the command that runs it by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginScript {
    pub path: PathBuf,
    pub command: String,
}

/// Single quotes for `sh`, shared with the window's `ssh -t` of a machine's login.
pub use termorcharness_platform::terminal::shell_quote;

fn text(value: &OsStr) -> io::Result<&str> {
    value
        .to_str()
        .ok_or_else(|| io::Error::other("valeur non UTF-8 dans le script de connexion"))
}

/// The text of the login script: `env -i` leaves nothing of the terminal's environment
/// but its kind and language, then sets the agent's own, as its sessions get it.
pub fn login_script_text(
    agent: &str,
    cwd: &Path,
    env: &[(OsString, OsString)],
    program: &OsStr,
    args: &[&str],
) -> io::Result<String> {
    let mut lines = vec![
        "#!/bin/sh".to_owned(),
        format!("# termorcharness : connexion d’un fournisseur de {agent}."),
        format!("# La clé se tape ici, dans {agent} : termorcharness ne la voit jamais."),
        format!("cd {} || exit 1", shell_quote(text(cwd.as_os_str())?)),
        "/usr/bin/env -i \\".to_owned(),
        "  TERM=\"${TERM:-xterm-256color}\" \\".to_owned(),
        "  COLORTERM=\"${COLORTERM:-}\" \\".to_owned(),
        "  LANG=\"${LANG:-en_US.UTF-8}\" \\".to_owned(),
    ];
    for (key, value) in env {
        let key = text(key)?;
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(io::Error::other(format!("variable invalide : {key}")));
        }
        lines.push(format!(
            "  {} \\",
            shell_quote(&format!("{key}={}", text(value)?))
        ));
    }
    let mut call = vec![shell_quote(text(program)?)];
    call.extend(args.iter().map(|arg| shell_quote(arg)));
    lines.push(format!("  {}", call.join(" ")));
    lines.extend([
        "status=$?".to_owned(),
        "echo".to_owned(),
        "if [ \"$status\" -eq 0 ]; then".to_owned(),
        "  echo \"Terminé : reviens dans termorcharness et vérifie, la connexion y apparaît.\""
            .to_owned(),
        "else".to_owned(),
        format!("  echo \"{agent} s’est arrêté (code $status).\""),
        "fi".to_owned(),
        "echo \"Tu peux fermer cette fenêtre.\"".to_owned(),
        "exit \"$status\"".to_owned(),
    ]);
    Ok(lines.join("\n") + "\n")
}

/// Runs `command` without stdin, killing it (and its group) after `timeout`.
fn run(mut command: Command, timeout: Duration) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn()?;
    let pipe = |reader: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut reader) = reader {
                let _ = reader.read_to_end(&mut bytes);
            }
            bytes
        })
    };
    let stdout = pipe(
        child
            .stdout
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    );
    let stderr = pipe(
        child
            .stderr
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    );
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            #[cfg(unix)]
            // SAFETY: a signal to the group this child leads, made above.
            unsafe {
                libc::killpg(child.id() as i32, libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("sans réponse après {} s", timeout.as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok(Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// The last lines of what a failed command printed, for its error.
fn failure(name: &str, output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let tail: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = tail[tail.len().saturating_sub(3)..].join(" · ");
    format!("{name} a échoué ({}) : {tail}", output.status)
}

/// Why the version could not be read.
#[derive(Debug)]
pub enum VersionError {
    /// The program is not on this machine.
    Missing,
    Failed(String),
}

impl AcpConfig {
    fn setup(&self) -> Result<&'static AgentSetup, String> {
        self.agent
            .setup
            .ok_or_else(|| format!("{} ne se règle pas depuis termorcharness", self.agent.name))
    }

    /// `<program> <args>` with the agent's environment, out of any sandbox: a command of
    /// its own, not a session (no ACP, no MCP server).
    pub fn side_command<S: AsRef<OsStr>>(&self, args: &[S]) -> io::Result<Command> {
        let program = self
            .program
            .first()
            .ok_or_else(|| io::Error::other("programme de l’agent ACP vide"))?;
        let mut command = Command::new(program);
        command.args(args);
        self.prepare(&mut command, None)?;
        self.apply_vault_env(&mut command)?;
        Ok(command)
    }

    /// The version its program prints; `Ok(None)` when it prints none.
    pub fn installed_version(&self) -> Result<Option<String>, VersionError> {
        let setup = self.setup().map_err(VersionError::Failed)?;
        let command = self
            .side_command(setup.version_args)
            .map_err(|e| VersionError::Failed(e.to_string()))?;
        let output = match run(command, SIDE_TIMEOUT) {
            Ok(output) => output,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(VersionError::Missing),
            Err(e) => return Err(VersionError::Failed(e.to_string())),
        };
        if !output.status.success() {
            return Err(VersionError::Failed(failure(self.agent.name, &output)));
        }
        let printed = String::from_utf8_lossy(&output.stdout);
        Ok(printed
            .split_whitespace()
            .last()
            .map(|word| word.trim_start_matches('v').to_owned()))
    }

    /// The providers it can reach and their connections, as its own command lists them.
    pub fn providers(&self) -> Result<Vec<AuthProvider>, String> {
        let setup = self.setup()?;
        let command = self
            .side_command(setup.auth.list)
            .map_err(|e| e.to_string())?;
        let output = run(command, SIDE_TIMEOUT).map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(failure(self.agent.name, &output));
        }
        (setup.auth.parse)(&output.stdout)
    }

    /// The providers declared in its configuration that it reaches without a connection,
    /// and the file where they are declared.
    pub fn configured_providers(&self) -> Result<Option<(Vec<String>, PathBuf)>, String> {
        let Some(configured) = &self.setup()?.auth.configured else {
            return Ok(None);
        };
        let command = self
            .side_command(configured.list)
            .map_err(|e| e.to_string())?;
        let output = run(command, SIDE_TIMEOUT).map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(failure(self.agent.name, &output));
        }
        let ids = (configured.parse)(&output.stdout);
        Ok(Some((ids, self.work_dir.join(configured.file))))
    }

    /// Signs one connection out. Only a connection its own list shows: an id from the
    /// window reaches its command line only once it is known there.
    pub fn sign_out(&self, provider: &str, credential: &str) -> Result<(), String> {
        let setup = self.setup()?;
        if !valid_id(provider) || !valid_id(credential) {
            return Err("connexion inconnue".into());
        }
        let known = self
            .providers()?
            .iter()
            .any(|p| p.id == provider && p.connections.iter().any(|c| c.id == credential));
        if !known {
            return Err(format!(
                "connexion introuvable chez {} : déjà retirée ?",
                self.agent.name
            ));
        }
        let command = self
            .side_command(&(setup.auth.logout)(provider, credential))
            .map_err(|e| e.to_string())?;
        let output = run(command, SIDE_TIMEOUT).map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(failure(self.agent.name, &output));
        }
        Ok(())
    }

    /// Writes the script a terminal runs to sign a provider in (`login` of its entry),
    /// private from creation because proxy URLs may contain credentials. Vault values stay out.
    pub fn login_script(&self) -> io::Result<LoginScript> {
        let setup = self.setup().map_err(io::Error::other)?;
        let program = self
            .program
            .first()
            .ok_or_else(|| io::Error::other("programme de l’agent ACP vide"))?;
        let mut command = Command::new(program);
        self.prepare(&mut command, None)?;
        let env: Vec<_> = command
            .get_envs()
            .filter(|(name, _)| {
                !["TERM", "COLORTERM", "LANG"]
                    .into_iter()
                    .any(|excluded| crate::same_env_name(name, excluded.as_ref()))
            })
            .filter_map(|(name, value)| Some((name.to_owned(), value?.to_owned())))
            .collect();
        let script = login_script_text(
            self.agent.name,
            &self.work_dir,
            &env,
            program,
            setup.auth.login,
        )?;
        // Terminal opens a `.command` as a script to run.
        let name = if cfg!(target_os = "macos") {
            "login.command"
        } else {
            "login.sh"
        };
        let path = self.work_dir.join(name);
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let staged = self
            .work_dir
            .join(format!("{name}.{}-{next}.part", std::process::id()));
        let mut file = termorcharness_platform::private_file(
            std::fs::OpenOptions::new().write(true).create_new(true),
        )
        .open(&staged)?;
        let written = (|| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(0o700))?;
            }
            #[cfg(windows)]
            termorcharness_platform::restrict_file(&staged)?;
            file.write_all(script.as_bytes())
        })();
        drop(file);
        let published = written.and_then(|()| std::fs::rename(&staged, &path));
        if published.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        published?;
        let command = format!("sh {}", shell_quote(text(path.as_os_str())?));
        Ok(LoginScript { path, command })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::{no_env, AcpAgent};

    #[test]
    fn the_program_is_the_named_one_then_the_installed_copy_then_the_path() {
        let path = || OsString::from("opencode");
        let copy = PathBuf::from("/data/runtime/opencode/2.2.6/opencode");
        assert_eq!(
            resolve(Some("/x/opencode".into()), Some(copy.clone()), path),
            "/x/opencode"
        );
        assert_eq!(resolve(Some("".into()), Some(copy.clone()), path), copy);
        assert_eq!(resolve(None, Some(copy.clone()), path), copy);
        assert_eq!(resolve(None, None, path), "opencode");
    }

    #[test]
    fn an_id_from_the_window_is_never_an_option() {
        for good in ["anthropic", "cred_01JX9", "openai-compatible", "a.b:c@d+e"] {
            assert!(valid_id(good), "{good}");
        }
        for bad in [
            "",
            "-h",
            "--standalone",
            "a b",
            "a/../b",
            "a;b",
            "é",
            &"x".repeat(129),
        ] {
            assert!(!valid_id(bad), "{bad}");
        }
    }

    #[test]
    fn a_variable_name_that_is_not_one_is_refused() {
        let env = [(OsString::from("A=B"), OsString::from("c"))];
        assert!(login_script_text("X", Path::new("/"), &env, "x".as_ref(), &[]).is_err());
    }

    /// The script, run by `sh`, gives its program the agent's environment and nothing of
    /// the terminal's but its kind: run here on a program that prints what it got.
    #[cfg(unix)]
    #[test]
    fn the_login_script_runs_the_program_with_the_agent_environment_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("dossier de l'agent");
        std::fs::create_dir_all(&folder).unwrap();
        let program = dir.path().join("faux programme");
        std::fs::write(
            &program,
            "#!/bin/sh\npwd > \"$OUT/pwd\"\nenv > \"$OUT/env\"\nfor a in \"$@\"; do echo \"[$a]\"; done > \"$OUT/args\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let env = vec![
            (OsString::from("OUT"), out.clone().into_os_string()),
            (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
            (
                OsString::from("CONFIG"),
                OsString::from(r#"{"a": "l'eau $HOME"}"#),
            ),
        ];
        let text = login_script_text(
            "Agent",
            &folder,
            &env,
            program.as_os_str(),
            &["auth", "login", "--x y"],
        )
        .unwrap();
        assert!(text.contains("termorcharness ne la voit jamais"));
        let script = dir.path().join("login.sh");
        std::fs::write(&script, &text).unwrap();
        let status = Command::new("/bin/sh")
            .arg(&script)
            .env("ANTHROPIC_API_KEY", "sk-ant-secret")
            .env("OPENAI_API_KEY", "sk-secret")
            .env("TERM", "xterm-test")
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let read = |name: &str| std::fs::read_to_string(out.join(name)).unwrap();
        assert_eq!(read("args"), "[auth]\n[login]\n[--x y]\n");
        assert_eq!(
            Path::new(read("pwd").trim()).canonicalize().unwrap(),
            folder.canonicalize().unwrap()
        );
        let env = read("env");
        assert!(env.contains("CONFIG={\"a\": \"l'eau $HOME\"}\n"), "{env}");
        assert!(env.contains("TERM=xterm-test\n"), "{env}");
        assert!(!env.contains("API_KEY"), "{env}");
        assert!(!env.contains("secret"), "{env}");
    }

    #[cfg(unix)]
    static AGENT: AcpAgent = AcpAgent {
        id: "essai",
        name: "Essai",
        logo: "",
        program: |_| "/bin/echo".into(),
        args: &[],
        agent_name: "essai",
        version: "1.0.0",
        env: no_env,
        loopback: false,
        setup: Some(&SETUP),
    };
    #[cfg(unix)]
    const SETUP: AgentSetup = AgentSetup {
        command: "essai",
        program_env: "TERMORCHARNESS_ESSAI",
        release: || None,
        version_args: &["essai", "v1.2.3"],
        auth: AgentAuth {
            list: &["[]"],
            parse: |bytes| serde_json::from_slice(bytes).map_err(|e| e.to_string()),
            login: &["login"],
            logout: |p, c| vec![p.into(), c.into()],
            configured: None,
        },
    };

    #[cfg(unix)]
    #[test]
    fn the_side_commands_read_the_version_and_the_list_of_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let config = AcpConfig::new(&AGENT, dir.path());
        assert_eq!(
            config.installed_version().unwrap().as_deref(),
            Some("1.2.3")
        );
        assert_eq!(config.providers().unwrap(), Vec::new());
        // Nothing listed: nothing signs out, whatever the window names.
        let refused = config.sign_out("anthropic", "cred_1").unwrap_err();
        assert!(refused.contains("introuvable"), "{refused}");
        assert_eq!(
            config.sign_out("--all", "x").unwrap_err(),
            "connexion inconnue"
        );
        let mut gone = config.clone();
        gone.program = vec![dir.path().join("absent").into()];
        assert!(matches!(
            gone.installed_version(),
            Err(VersionError::Missing)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_hangs_is_killed() {
        let mut command = Command::new("/bin/sleep");
        command.arg("30");
        let started = Instant::now();
        let error = run(command, Duration::from_millis(200)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn the_login_script_is_private_and_runs_the_login_of_the_entry() {
        use std::os::unix::fs::PermissionsExt;
        use termorcharness_core::engine_env::{SecretEnv, SecretValue};
        const PROXY: &str = "http://test-user:p'ass@proxy.invalid:8080";
        const CA: &str = "/test/private ca.pem";
        if std::env::var("HTTPS_PROXY").as_deref() != Ok(PROXY)
            || std::env::var("CURL_CA_BUNDLE").as_deref() != Ok(CA)
        {
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "setup::tests::the_login_script_is_private_and_runs_the_login_of_the_entry",
                ])
                .env("HTTPS_PROXY", PROXY)
                .env("CURL_CA_BUNDLE", CA)
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut config = AcpConfig::new(&AGENT, dir.path());
        config.secret_env = SecretEnv::new(vec![(
            "OPENROUTER_API_KEY".into(),
            SecretValue::new("dummy-vault-token".into()),
        )]);
        let script = config.login_script().unwrap();
        assert!(script.path.starts_with(dir.path().join("acp/essai")));
        let mode = std::fs::metadata(&script.path)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        let text = std::fs::read_to_string(&script.path).unwrap();
        assert!(text.contains("'/bin/echo' 'login'"));
        assert!(text.contains("/usr/bin/env -i"));
        assert!(text.contains(&shell_quote(&format!("HTTPS_PROXY={PROXY}"))));
        assert!(text.contains(&shell_quote(&format!("CURL_CA_BUNDLE={CA}"))));
        assert!(!text.contains("OPENROUTER_API_KEY") && !text.contains("dummy-vault-token"));
        assert!(script.command.starts_with("sh '"), "{}", script.command);
        // Written again, the same file.
        assert_eq!(config.login_script().unwrap().path, script.path);
    }
}
