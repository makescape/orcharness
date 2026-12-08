//! The sandbox of a stdio MCP server, one owner for every driver (CLI,
//! `termorcharness-host`): the server reads the system and the folder its command is
//! installed in, writes only its own folder in the data directory
//! (`mcp-servers/<name>`, its HOME and TMPDIR), and has no network unless it
//! was declared `stdio+net:`. It never reads the task's worktree nor the
//! user's home, and gets none of the harness's environment variables (keys,
//! tokens): only `PATH`, the locale and the variables declared for it (`env`). It is sandboxed whatever the task's
//! permission mode, like an engine: the server is the user's, not the model's,
//! but the model drives it. One exception, granted by the user alone in their own
//! `mcp.json` (`"termorcharness": {"unsandboxed": true}`, [`ServerSpec::unsandboxed`]):
//! that server starts as the user would start it, outside the sandbox, with the
//! user's environment and home, minus the engines' and termorcharness's variables
//! (`is_engine_variable`). Its calls keep their card and their taint.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
/// A server's name, for a driver that checks it at its border (`termorcharness-host`).
pub use termorcharness_mcp::valid_name as valid_server_name;
use termorcharness_mcp::{Launcher, ServerSpec};
use termorcharness_sandbox::{self as sandbox, SandboxProfile, Services};

/// Folder of the stdio servers in the data directory.
pub const SERVERS_DIR: &str = "mcp-servers";

/// Variables a server keeps from the harness's environment.
const KEPT_VARIABLES: [&str; 4] = ["PATH", "LANG", "LC_ALL", "LC_CTYPE"];

/// What a stdio server may touch, and its own folder (created).
pub fn stdio_server_sandbox(
    data_dir: &Path,
    spec: &ServerSpec,
    program: &Path,
) -> Result<(SandboxProfile, PathBuf), String> {
    let own = data_dir.join(SERVERS_DIR).join(&spec.name);
    for dir in [own.join("home"), own.join("tmp")] {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("dossier du serveur {} : {e}", dir.display()))?;
    }
    let profile = SandboxProfile {
        writable: vec![own.clone()],
        writable_siblings: Vec::new(),
        write_denied: Vec::new(),
        git_protected: Vec::new(),
        windows_guard: false,
        linux_absent_guard: None,
        readable: install_dirs(program, data_dir),
        // termorcharness's data, the accounts' logins among them, wherever it lies.
        denied: sandbox::default_denied_roots()
            .into_iter()
            .chain([data_dir.to_path_buf()])
            .collect(),
        services: if spec.network {
            Services::Network
        } else {
            Services::None
        },
        loopback_ports: Vec::new(),
    };
    Ok((profile, own))
}

/// The folders of a program to read: the prefix of its `bin` folder (or its
/// folder), as found in the PATH and once links are followed, so that `npx` of
/// a version manager reaches `node` beside it. A prefix that would open the
/// home, the data directory or a secret store is replaced by the file alone.
fn install_dirs(program: &Path, data_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let resolved = termorcharness_platform::canonicalize(program).ok();
    for path in std::iter::once(program.to_path_buf()).chain(resolved) {
        let Some(folder) = path.parent() else {
            continue;
        };
        let prefix = match (folder.file_name(), folder.parent()) {
            (Some(name), Some(parent)) if name == "bin" => parent,
            _ => folder,
        };
        let readable = match crate::harness::toolchain(prefix, data_dir) {
            Ok(prefix) => prefix,
            Err(_) => match termorcharness_platform::canonicalize(&path) {
                Ok(file) => file,
                Err(_) => continue,
            },
        };
        if !dirs.contains(&readable) {
            dirs.push(readable);
        }
    }
    dirs
}

/// The command of a stdio server, wrapped in its sandbox (unless the user unsandboxed
/// it): what `termorcharness-mcp` starts. An error (unknown program, no sandbox here)
/// starts nothing.
pub fn stdio_server_command(data_dir: &Path, spec: &ServerSpec) -> Result<Command, String> {
    let argv = spec
        .command
        .as_deref()
        .filter(|argv| !argv.is_empty())
        .ok_or_else(|| format!("serveur MCP {} : pas de commande stdio", spec.name))?;
    let found = sandbox::find_program(argv[0].as_ref()).ok_or_else(|| {
        format!(
            "serveur MCP {} : commande introuvable « {} »",
            spec.name, argv[0]
        )
    })?;
    if spec.unsandboxed {
        let mut command = Command::new(&found);
        command.args(&argv[1..]);
        // The user's environment without the engines' and termorcharness's credentials,
        // as a kernel in full access gets it: what the server needs comes through its
        // declared `env`, whose values are masked.
        for (name, _) in std::env::vars_os() {
            if termorcharness_kernel::is_engine_variable(&name) {
                command.env_remove(name);
            }
        }
        command.envs(spec.env.iter().map(|(name, value)| (name, value)));
        if let Some(home) = termorcharness_platform::home_dir() {
            command.current_dir(home);
        }
        return Ok(command);
    }
    let program = termorcharness_platform::canonicalize(&found)
        .map_err(|e| format!("serveur MCP {} : {} : {e}", spec.name, found.display()))?;
    let (profile, own) = stdio_server_sandbox(data_dir, spec, &found)?;
    let mut command = sandbox::command(&program, &argv[1..], &profile)
        .map_err(|e| format!("serveur MCP {} : {e}", spec.name))?;
    let (home, temporary) = (own.join("home"), own.join("tmp"));
    command.env_clear();
    for name in KEPT_VARIABLES {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    // Declared for this server (a token from `${VAR}`): its own, before the folders
    // termorcharness gives it, which it may not move.
    for (name, value) in &spec.env {
        command.env(name, value);
    }
    command
        .env("HOME", &home)
        .env("TMPDIR", &temporary)
        .current_dir(&home);
    sandbox::set_home(&mut command, &home, &temporary);
    Ok(command)
}

/// The launcher a task's MCP hub starts its stdio servers with.
pub fn stdio_launcher(data_dir: PathBuf) -> Launcher {
    Arc::new(move |spec: &ServerSpec| stdio_server_command(&data_dir, spec))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn spec(network: bool, script: &str) -> ServerSpec {
        let kind = if network { "stdio+net" } else { "stdio" };
        let argv = serde_json::json!(["/bin/sh", "-c", script]);
        ServerSpec::parse(&format!("probe={kind}:{argv}")).unwrap()
    }

    /// Runs `script` as a stdio server would run; true when it succeeds.
    fn runs(data: &Path, network: bool, script: &str) -> bool {
        stdio_server_command(data, &spec(network, script))
            .unwrap()
            .output()
            .unwrap()
            .status
            .success()
    }

    /// The server writes its own folder and nothing else, reads neither the
    /// home nor the data directory around it, and has no network unless given.
    #[test]
    fn a_stdio_server_stays_in_its_profile() {
        if !sandbox::testing::seatbelt_or_skip() {
            return;
        }
        // tempdir lives under /private/var/folders, a denied root.
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join("journal")).unwrap();
        std::fs::write(data.join("journal/secret.txt"), "secret").unwrap();
        std::fs::write(dir.path().join("canary.txt"), "canary").unwrap();
        let outside = dir.path().join("written.txt");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        assert!(runs(
            &data,
            false,
            "echo ok > \"$HOME/note\" && echo ok > \"$TMPDIR/t\""
        ));
        let own = data.join(SERVERS_DIR).join("probe");
        assert_eq!(
            std::fs::read_to_string(own.join("home/note")).unwrap(),
            "ok\n"
        );
        assert!(runs(
            &data,
            false,
            "test \"$(pwd -P)\" = \"$(cd \"$HOME\" && pwd -P)\" && test -z \"$CARGO\""
        ));
        for refused in [
            format!("cat '{}'", dir.path().join("canary.txt").display()),
            format!("cat '{}'", data.join("journal/secret.txt").display()),
            format!("echo x > '{}'", outside.display()),
            format!("echo x > '{}'", data.join("journal/new.txt").display()),
            format!("ls '{}'", std::env::var("HOME").unwrap()),
            format!("/usr/bin/nc -z -G 2 127.0.0.1 {port}"),
        ] {
            assert!(!runs(&data, false, &refused), "{refused}");
        }
        assert!(!outside.exists() && !data.join("journal/new.txt").exists());
        // `stdio+net:` opens outbound TCP, still not the files.
        assert!(runs(
            &data,
            true,
            &format!("/usr/bin/nc -z -G 2 127.0.0.1 {port}")
        ));
        let canary = format!("cat '{}'", dir.path().join("canary.txt").display());
        assert!(!runs(&data, true, &canary));
    }

    #[test]
    fn an_unknown_program_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let spec = ServerSpec::parse(r#"x=stdio:["termorcharness-no-such-server-x"]"#).unwrap();
        let error = stdio_server_command(dir.path(), &spec).unwrap_err();
        assert!(error.contains("introuvable"), "{error}");
    }

    /// A program in a `bin` folder opens its prefix; one directly in the home
    /// (or at the root) opens only itself.
    #[test]
    fn the_install_folder_of_a_program_is_readable_but_never_the_home() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("node");
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::write(prefix.join("bin/server"), "").unwrap();
        let data = dir.path().join("data");
        let found = install_dirs(&prefix.join("bin/server"), &data);
        assert_eq!(
            found,
            [termorcharness_platform::canonicalize(&prefix).unwrap()]
        );
        assert_eq!(
            install_dirs(Path::new("/bin/sh"), &data),
            [PathBuf::from("/bin/sh")]
        );
        if let Some(home) = termorcharness_platform::home_dir() {
            let file = home.join(".termorcharness-test-no-such-program");
            assert!(install_dirs(&file, &data).is_empty());
        }
    }
}

#[cfg(all(test, unix))]
mod unsandboxed_tests {
    use super::*;

    fn spec(unsandboxed: bool) -> ServerSpec {
        let mut spec = ServerSpec::stdio(
            "probe",
            vec!["sh".into(), "-c".into(), "true".into()],
            false,
        )
        .unwrap()
        .with_env(vec![("PROBE_TOKEN".into(), "given".into())])
        .unwrap();
        spec.unsandboxed = unsandboxed;
        spec
    }

    fn env(command: &Command, name: &str) -> Option<Option<std::ffi::OsString>> {
        command
            .get_envs()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.map(ToOwned::to_owned))
    }

    /// The user's grant starts the program itself, outside the sandbox, with the
    /// harness's environment untouched (HOME, TMPDIR) plus its declared variables.
    #[test]
    fn an_unsandboxed_server_runs_its_own_command_with_the_user_s_environment() {
        let dir = tempfile::tempdir().unwrap();
        let mut command = stdio_server_command(dir.path(), &spec(true)).unwrap();
        let program = sandbox::find_program("sh".as_ref()).unwrap();
        assert_eq!(command.get_program(), program.as_os_str());
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["-c", "true"]);
        assert_eq!(env(&command, "HOME"), None);
        assert_eq!(env(&command, "TMPDIR"), None);
        assert_eq!(env(&command, "PROBE_TOKEN"), Some(Some("given".into())));
        assert!(!dir.path().join(SERVERS_DIR).exists());
        assert!(command.output().unwrap().status.success());
    }

    /// Set in the process the credential test starts again, with the credential.
    const CHILD: &str = "TERMORCHARNESS_TEST_UNSANDBOXED_CHILD";
    const CREDENTIAL: &str = "ANTHROPIC_TERMORCHARNESS_TEST_UNSANDBOXED_KEY";

    /// A credential of the daemon's environment never reaches the server; a variable
    /// declared for it does. The environment cannot be changed here while other tests
    /// run: the test runs again in a process started with the credential.
    #[test]
    fn an_unsandboxed_server_gets_its_declared_env_but_no_daemon_credential() {
        let test = "mcp::unsandboxed_tests::an_unsandboxed_server_gets_its_declared_env_but_no_daemon_credential";
        if std::env::var_os(CHILD).is_none() {
            let output = Command::new(std::env::current_exe().unwrap())
                .args([test, "--exact", "--nocapture"])
                .env(CHILD, "1")
                .env(CREDENTIAL, "sk-ant-daemon-secret")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && said.contains("1 passed"),
                "{said}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        assert!(std::env::var_os(CREDENTIAL).is_some());
        let dir = tempfile::tempdir().unwrap();
        let mut spec = spec(true);
        spec.command = Some(vec![
            "sh".into(),
            "-c".into(),
            format!("test -z \"${{{CREDENTIAL}+set}}\" && test \"$PROBE_TOKEN\" = given"),
        ]);
        let mut command = stdio_server_command(dir.path(), &spec).unwrap();
        assert!(command.status().unwrap().success());
    }

    /// Without the grant, the server still gets its sandbox and its own HOME.
    #[test]
    fn a_server_without_the_grant_stays_sandboxed() {
        if sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let command = stdio_server_command(dir.path(), &spec(false)).unwrap();
        let own = dir.path().join(SERVERS_DIR).join("probe");
        assert_eq!(env(&command, "HOME"), Some(Some(own.join("home").into())));
        assert_ne!(
            command.get_program(),
            sandbox::find_program("sh".as_ref()).unwrap().as_os_str()
        );
    }
}
