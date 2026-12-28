//! The agents of the Agent Client Protocol (<https://agentclientprotocol.com>) that this
//! machine can run: those of [`KNOWN`] whose program is installed, and those the user declares
//! in `~/.config/orcharness/acp-agents.json`. Kernel and Bash share no crate but the wire
//! contract: each has this file, and a test of the Kernel keeps the two the same.
//!
//! ```json
//! {"agents": {"my-agent": {"name": "My agent", "command": "my-agent", "args": ["acp"],
//!   "env": {"MY_AGENT_TELEMETRY": "0"}, "inherit": ["MY_AGENT_API_KEY"],
//!   "login": [".my-agent/auth.json"]}}}
//! ```
//!
//! Nothing here is an agent's own validation: a harness confines the program, serves it its
//! tools and stops it when it acts without them. An agent gets a home of its own, where
//! [`Agent::links`] puts its sign-in.

use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// The user's file, in orcharness's folder of their configuration.
pub const FILE: &str = "acp-agents.json";

/// An ACP agent and how it is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    /// Its name in sessions, journals and `delegate`: letters, digits and dashes.
    pub id: String,
    /// The name shown to the user.
    pub name: String,
    /// Its program: an absolute path, or a name looked up in the PATH.
    pub command: String,
    /// What makes it speak ACP on its standard input and output.
    pub args: Vec<String>,
    /// Its own variables.
    pub env: BTreeMap<String, String>,
    /// The user's variables it gets, an API key for instance.
    pub inherit: Vec<String>,
    /// Where it keeps its sign-in, from the user's home. Empty: where programs usually do
    /// ([`Agent::links`]).
    pub login: Vec<String>,
}

/// An agent whose program is on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The agent.
    pub agent: Agent,
    /// Its program, absolute.
    pub program: PathBuf,
}

impl Found {
    /// Additional read-only paths of a directly declared Python virtual environment:
    /// its configuration, package directory and, for an interpreter link, the
    /// containing bin directory. Never the installation or an external link target.
    pub fn python_installation(&self) -> Vec<PathBuf> {
        #[cfg(unix)]
        if let Some(paths) = self.venv() {
            return paths;
        }
        Vec::new()
    }

    #[cfg(unix)]
    fn venv(&self) -> Option<Vec<PathBuf>> {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

        let script = &self.program;
        let bin = script.parent()?;
        let root = bin.parent()?;
        if !script.is_absolute()
            || script.as_os_str() != OsStr::new(&self.agent.command)
            || bin.file_name()? != "bin"
            || root.parent().is_none()
        {
            return None;
        }
        let owner = root.symlink_metadata().ok()?.uid();
        // SAFETY: geteuid has no arguments or data dependencies.
        let me = unsafe { libc::geteuid() };
        if owner != me && owner != 0 {
            return None;
        }
        for parent in root.ancestors().skip(1) {
            let meta = parent.symlink_metadata().ok()?;
            // Root-owned sticky temporary directories protect each user's entry.
            if !meta.is_dir()
                || (meta.uid() != 0 && meta.uid() != me)
                || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
            {
                return None;
            }
        }
        let direct = |path: &Path| {
            let meta = path.symlink_metadata().ok()?;
            (meta.uid() == owner
                && meta.mode() & 0o022 == 0
                && !meta.is_symlink()
                && path.canonicalize().ok()?.as_os_str() == path.as_os_str())
            .then_some(meta)
        };
        if !direct(root)?.is_dir() || !direct(bin)?.is_dir() {
            return None;
        }
        let read = |path: &Path, first_line: bool| {
            let meta = direct(path)?;
            if !meta.is_file() || meta.nlink() != 1 || (first_line && meta.mode() & 0o111 == 0) {
                return None;
            }
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)
                .ok()?;
            let opened = file.metadata().ok()?;
            if opened.dev() != meta.dev() || opened.ino() != meta.ino() {
                return None;
            }
            let mut bytes = Vec::new();
            file.take(if first_line { 1024 } else { 8193 })
                .read_to_end(&mut bytes)
                .ok()?;
            if first_line {
                bytes.truncate(bytes.iter().position(|b| *b == b'\n')?);
            } else if bytes.len() > 8192 || bytes.len() as u64 != meta.len() {
                return None;
            }
            String::from_utf8(bytes).ok().filter(|s| !s.contains('\0'))
        };
        let line = read(script, true)?;
        let interpreter = Path::new(line.strip_prefix("#!")?);
        let name = interpreter.file_name()?.to_str()?;
        if interpreter == script
            || bin.join(name).as_os_str() != interpreter.as_os_str()
            || line.contains(char::is_whitespace)
        {
            return None;
        }
        let config = root.join("pyvenv.cfg");
        let contents = read(&config, false)?;
        // Never follow "home", "executable", or any other path from pyvenv.cfg.
        let mut fields = BTreeMap::new();
        for line in contents.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let (key, value) = line.split_once('=')?;
            let key = key.trim().to_ascii_lowercase();
            if key.is_empty() || fields.insert(key, value.trim()).is_some() {
                return None;
            }
        }
        if fields.get("include-system-site-packages") != Some(&"false")
            || fields
                .get("implementation")
                .is_some_and(|s| *s != "CPython")
        {
            return None;
        }
        let version = match (fields.get("version_info"), fields.get("version")) {
            (Some(version), None) | (None, Some(version)) => version,
            _ => return None,
        };
        let (minor, patch) = version.strip_prefix("3.")?.split_once('.')?;
        if [minor, patch]
            .iter()
            .any(|n| n.is_empty() || n.len() > 3 || !n.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        let python = format!("python3.{minor}");
        if !matches!(name, "python" | "python3") && name != python {
            return None;
        }
        let lib = root.join("lib");
        let version = lib.join(python);
        let packages = version.join("site-packages");
        for path in [&lib, &version, &packages] {
            if !direct(path)?.is_dir() {
                return None;
            }
        }
        let meta = interpreter.symlink_metadata().ok()?;
        if meta.uid() != owner
            || meta.nlink() != 1
            || (!meta.is_symlink() && !direct(interpreter)?.is_file())
            || !executable(interpreter)
        {
            return None;
        }
        let mut reads = vec![config, packages];
        if meta.is_symlink() {
            reads.push(bin.to_owned());
        }
        Some(reads)
    }
}

/// Agents of the official registry (<https://agentclientprotocol.com/registry>, read on
/// 23/12/2026) that a command of their own starts: id, name, command, arguments. Those a
/// harness drives otherwise are left out: Claude Code, Codex, Grok, OpenCode, Antigravity.
const KNOWN: &[(&str, &str, &str, &[&str])] = &[
    ("amp", "Amp", "amp-acp", &[]),
    ("auggie", "Auggie", "auggie", &["--acp"]),
    ("autohand", "Autohand Code", "autohand", &["--acp"]),
    ("bob", "Bob", "bob", &["acp"]),
    ("cline", "Cline", "cline", &["--acp"]),
    ("codebuddy", "Codebuddy Code", "codebuddy", &["--acp"]),
    ("copilot", "GitHub Copilot", "copilot", &["--acp"]),
    ("cortex", "Cortex Code", "cortex", &["acp", "serve"]),
    ("cursor", "Cursor", "cursor-agent", &["acp"]),
    ("devin", "Devin", "devin", &["acp"]),
    ("dirac", "Dirac", "dirac", &["--acp"]),
    ("gemini", "Gemini CLI", "gemini", &["--acp"]),
    ("goose", "goose", "goose", &["acp"]),
    ("harn", "Harn", "harn", &["serve", "acp"]),
    ("junie", "Junie", "junie", &["--acp=true"]),
    ("kilo", "Kilo", "kilo", &["acp"]),
    ("kimchi", "Kimchi", "kimchi", &["--mode", "acp"]),
    ("kimi", "Kimi Code", "kimi", &["acp"]),
    ("kiro", "Kiro CLI", "kiro-cli", &["acp"]),
    ("mistral-vibe", "Mistral Vibe", "vibe-acp", &[]),
    ("muse", "Muse Code", "muse", &["acp"]),
    ("pi", "pi", "pi-acp", &[]),
    ("qoder", "Qoder CLI", "qodercli", &["--acp"]),
    ("qwen", "Qwen Code", "qwen", &["--acp"]),
    ("stakpak", "Stakpak", "stakpak", &["acp"]),
    ("vtcode", "VT Code", "vtcode", &["acp"]),
];

/// Variables an agent of [`KNOWN`] needs to speak ACP, or not to update itself meanwhile.
const KNOWN_ENV: &[(&str, &str, &str)] = &[
    ("auggie", "AUGMENT_DISABLE_AUTO_UPDATE", "1"),
    ("muse", "MUSE_EXPERIMENTAL_ACP", "on"),
    ("vtcode", "VT_ACP_ENABLED", "1"),
];

/// Ids the harnesses give their own engines: no agent takes one.
const RESERVED: &[&str] = &[
    "acp",
    "agy",
    "api",
    "chatgpt",
    "claude",
    "claude-bash",
    "codex",
    "grok",
    "native",
    "opencode",
    "openrouter",
];

/// Orcharness's folder of the user's configuration: `$XDG_CONFIG_HOME/orcharness`, else
/// `~/.config/orcharness`.
pub fn config_dir() -> Option<PathBuf> {
    let absolute = |name: &str| {
        let path = std::env::var_os(name).map(PathBuf::from);
        path.filter(|path| path.is_absolute())
    };
    let config = absolute("XDG_CONFIG_HOME");
    let config = config.or_else(|| Some(absolute("HOME")?.join(".config")))?;
    Some(config.join("orcharness"))
}

/// The agents whose program is in `path` (a `PATH`), the user's first; and what is wrong
/// with the user's file, whose other agents are kept. One the user did not name counts only
/// if its program answers: a terminal may put a launcher of that name there, for a program
/// that is not installed (cmux does).
pub fn found(config_dir: Option<&Path>, path: &OsStr) -> (Vec<Found>, Vec<String>) {
    let (declared, mut problems) = match config_dir {
        Some(dir) => declared(&dir.join(FILE)),
        None => Default::default(),
    };
    let mut agents: Vec<(bool, Agent)> = declared.into_iter().map(|agent| (true, agent)).collect();
    for known in known() {
        // The user's own words on an agent win over ours.
        if agents.iter().all(|(_, agent)| agent.id != known.id) {
            agents.push((false, known));
        }
    }
    let mut found = Vec::new();
    for (named, agent) in agents {
        match program(&agent.command, path) {
            Some(program) if named || answers(&program, &agent.env, path) => {
                found.push(Found { agent, program });
            }
            None if named => {
                problems.push(format!("{}: {} is not installed", agent.id, agent.command));
            }
            _ => {}
        }
    }
    (found, problems)
}

/// Whether `program --version` succeeds, asked once for a file as it is.
fn answers(program: &Path, env: &BTreeMap<String, String>, path: &OsStr) -> bool {
    static KNOWN: Mutex<BTreeMap<(PathBuf, Option<SystemTime>), bool>> =
        Mutex::new(BTreeMap::new());
    const LIMIT: Duration = Duration::from_secs(5);
    let changed = program.metadata().and_then(|meta| meta.modified()).ok();
    let key = (program.to_path_buf(), changed);
    let mut known = KNOWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(answer) = known.get(&key) {
        return *answer;
    }
    let spawned = Command::new(program)
        .arg("--version")
        .env("PATH", path)
        .envs(env)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let answer = spawned.is_ok_and(|mut child| {
        let until = Instant::now() + LIMIT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    });
    known.insert(key, answer);
    answer
}

fn known() -> impl Iterator<Item = Agent> {
    KNOWN.iter().map(|(id, name, command, args)| Agent {
        id: (*id).into(),
        name: (*name).into(),
        command: (*command).into(),
        args: args.iter().map(|arg| (*arg).into()).collect(),
        env: KNOWN_ENV
            .iter()
            .filter(|(agent, ..)| agent == id)
            .map(|(_, name, value)| ((*name).into(), (*value).into()))
            .collect(),
        inherit: Vec::new(),
        login: Vec::new(),
    })
}

/// The agents of the user's `file`, and what is wrong with it. No file: none.
pub fn declared(file: &Path) -> (Vec<Agent>, Vec<String>) {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Default::default(),
        Err(error) => return (Vec::new(), vec![format!("{}: {error}", file.display())]),
    };
    let root: Value = match serde_json::from_str(&text) {
        Ok(root) => root,
        Err(error) => return (Vec::new(), vec![format!("{}: {error}", file.display())]),
    };
    let Some(agents) = root["agents"].as_object() else {
        let why = format!("{}: no `agents` object", file.display());
        return (Vec::new(), vec![why]);
    };
    let (mut read, mut problems) = (Vec::new(), Vec::new());
    for (id, entry) in agents {
        match agent(id, entry) {
            Ok(agent) => read.push(agent),
            Err(why) => problems.push(format!("{id}: {why}")),
        }
    }
    (read, problems)
}

fn agent(id: &str, entry: &Value) -> Result<Agent, String> {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if id.is_empty() || id.len() > 40 || !id.chars().all(plain) || id.starts_with('-') {
        return Err("an id has 1 to 40 lowercase letters, digits or dashes".into());
    }
    if RESERVED.contains(&id) {
        return Err("this id is an engine of orcharness".into());
    }
    let command = entry["command"].as_str().unwrap_or_default().trim();
    if command.is_empty() {
        return Err("`command` is missing".into());
    }
    if command.contains('/') && !Path::new(command).is_absolute() {
        return Err("`command` is a name or an absolute path".into());
    }
    let list = |key: &str| -> Result<Vec<String>, String> {
        let words = match &entry[key] {
            Value::Null => return Ok(Vec::new()),
            Value::Array(words) => words,
            _ => return Err(format!("`{key}` is a list of strings")),
        };
        let words = words.iter().map(|word| word.as_str().map(str::to_owned));
        let words: Option<Vec<String>> = words.collect();
        words.ok_or_else(|| format!("`{key}` is a list of strings"))
    };
    let mut env = BTreeMap::new();
    match &entry["env"] {
        Value::Null => {}
        Value::Object(map) => {
            for (name, value) in map {
                let value = value.as_str().ok_or("`env` holds strings")?;
                env.insert(name.clone(), value.to_owned());
            }
        }
        _ => return Err("`env` is an object".into()),
    }
    let login = list("login")?;
    if let Some(path) = login.iter().find(|path| !inside(path)) {
        return Err(format!("`login`: {path:?} is not a path inside the home"));
    }
    Ok(Agent {
        id: id.into(),
        name: entry["name"]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(id)
            .into(),
        command: command.into(),
        args: list("args")?,
        env,
        inherit: list("inherit")?,
        login,
    })
}

/// Whether `path` stays inside the folder it is taken from, and is not that folder.
fn inside(path: &str) -> bool {
    let mut parts = Path::new(path).components().peekable();
    parts.peek().is_some() && parts.all(|part| matches!(part, Component::Normal(_)))
}

/// The program `command` names, in the absolute folders of `path`.
fn program(command: &str, path: &OsStr) -> Option<PathBuf> {
    let named = Path::new(command);
    if named.is_absolute() {
        return executable(named).then(|| named.to_path_buf());
    }
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(command))
        .find(|file| executable(file))
}

fn executable(file: &Path) -> bool {
    let Ok(meta) = file.metadata() else {
        return false;
    };
    #[cfg(unix)]
    let runs = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let runs = true;
    meta.is_file() && runs
}

impl Agent {
    /// What of the user's home `home` its own home holds: `(place in it, where it is)`, for
    /// what exists. Its `login`, else the folders a program named so usually has, and on
    /// macOS the keychain, which programs find by the home.
    pub fn links(&self, home: &Path) -> Vec<(PathBuf, PathBuf)> {
        let program = Path::new(&self.command).file_stem();
        let program = program.unwrap_or_default().to_string_lossy();
        let mut places: Vec<String> = self.login.clone();
        if places.is_empty() {
            let mut names = vec![self.id.clone(), program.into_owned()];
            names.dedup();
            for name in names {
                places.extend([
                    format!(".{name}"),
                    format!(".{name}.json"),
                    format!(".config/{name}"),
                    format!(".local/share/{name}"),
                ]);
            }
        }
        if cfg!(target_os = "macos") {
            places.push("Library/Keychains".into());
        }
        let places = places.into_iter().map(PathBuf::from);
        let all = places.map(|place| (place.clone(), home.join(place)));
        all.filter(|(_, real)| real.exists()).collect()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn install(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let file = dir.join(name);
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Filesystem evidence only. No agent or interpreter is run.
    fn declared_python(root: &Path) -> Found {
        use std::fs;
        let bin = root.join("bin");
        let mode = |mode| fs::Permissions::from_mode(mode);
        for folder in [
            "",
            "bin",
            "lib",
            "lib/python3.13",
            "lib/python3.13/site-packages",
        ] {
            let dir = root.join(folder);
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, mode(0o700)).unwrap();
        }
        let config = root.join("pyvenv.cfg");
        fs::write(&config, "home = /not-a-grant\nimplementation = CPython\nversion_info = 3.13.18\ninclude-system-site-packages = false\n").unwrap();
        fs::set_permissions(&config, mode(0o600)).unwrap();
        let program = bin.join("agent-acp");
        fs::write(&program, format!("#!{}/python\n", bin.display())).unwrap();
        fs::set_permissions(&program, mode(0o711)).unwrap();
        let outside = root.parent().unwrap().join("python3.13");
        fs::write(&outside, []).unwrap();
        fs::set_permissions(&outside, mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&outside, bin.join("python")).unwrap();
        let agent = agent("python-agent", &serde_json::json!({"command":program})).unwrap();
        Found { agent, program }
    }

    #[test]
    fn declared_python_installation_needs_the_environment_not_the_entire_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("venv");
        let found = declared_python(&root);
        assert_eq!(
            found.python_installation(),
            [
                root.join("pyvenv.cfg"),
                root.join("lib/python3.13/site-packages"),
                root.join("bin")
            ]
        );
        let python = root.join("bin/python3.13");
        std::fs::rename(root.parent().unwrap().join("python3.13"), &python).unwrap();
        std::fs::write(&found.program, format!("#!{}\n", python.display())).unwrap();
        std::fs::write(
            root.join("pyvenv.cfg"),
            "version = 3.13.1\ninclude-system-site-packages = false\n",
        )
        .unwrap();
        assert_eq!(
            found.python_installation(),
            [
                root.join("pyvenv.cfg"),
                root.join("lib/python3.13/site-packages")
            ]
        );
    }

    #[test]
    fn python_installation_requires_a_direct_declared_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("venv");
        let mut found = declared_python(&root);
        let command = std::mem::replace(&mut found.agent.command, "agent-acp".into());
        assert!(found.python_installation().is_empty());
        found.agent.command = command;
        let bin = root.join("bin");
        let bin = bin.display();
        for line in [
            "#!/usr/bin/env python\n".to_owned(),
            format!("#!{bin}/python -I\n"),
            format!("#!{bin}/../bin/python\n"),
            format!("#!{bin}/python"),
            format!("#!{bin}/agent-acp\n"),
            format!("#!{bin}/python3.14\n"),
            format!("#!{}/python3.13\n", root.parent().unwrap().display()),
        ] {
            std::fs::write(&found.program, line).unwrap();
            assert!(found.python_installation().is_empty());
        }
    }

    #[test]
    fn python_installation_refuses_ambiguous_config_and_unverified_packages() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("venv");
        let found = declared_python(&root);
        let config = root.join("pyvenv.cfg");
        let contents = std::fs::read_to_string(&config).unwrap();
        for value in [
            String::new(),
            contents.replace("false", "true"),
            contents.replace("CPython", "Other"),
            contents.replace("3.13.18", "3.12.18"),
            contents.replace("3.13.18", "3.13/../../x.0"),
            format!("{contents}version_info = 3.13.18\n"),
            format!("{contents}version = 3.13.1\n"),
            format!("{contents}Include-System-Site-Packages = true\n"),
            format!("{contents}ignored = {}", "x".repeat(8192)),
        ] {
            std::fs::write(&config, value).unwrap();
            assert!(found.python_installation().is_empty());
        }
        std::fs::remove_file(config).unwrap();
        assert!(found.python_installation().is_empty());
    }

    #[test]
    fn python_installation_rejects_links_and_shared_files() {
        use std::fs;
        for name in [
            "",
            "bin",
            "bin/agent-acp",
            "pyvenv.cfg",
            "lib",
            "lib/python3.13",
            "lib/python3.13/site-packages",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap().join("venv");
            let found = declared_python(&root);
            let path = if name.is_empty() {
                root.clone()
            } else {
                root.join(name)
            };
            let moved = root.parent().unwrap().join("elsewhere");
            fs::rename(&path, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &path).unwrap();
            assert!(found.python_installation().is_empty());
            fs::remove_file(&path).unwrap();
            if moved.is_file() {
                fs::hard_link(&moved, &path).unwrap();
                assert!(found.python_installation().is_empty());
            } else {
                fs::rename(&moved, &path).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
                assert!(found.python_installation().is_empty());
            }
        }
    }

    /// An installed agent of the registry is there by itself, the user's own by its line of
    /// the file, and what is wrong with one line costs that line alone.
    #[test]
    fn an_agent_is_found_when_its_program_is_installed_or_declared() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, config) = (dir.path().join("bin"), dir.path().join("config"));
        for name in ["gemini", "mine", "goose"] {
            install(&bin, name);
        }
        // A launcher whose program is not there.
        install(&bin, "muse");
        std::fs::write(
            bin.join("muse"),
            "#!/bin/sh\necho not found >&2\nexit 127\n",
        )
        .unwrap();
        std::fs::create_dir_all(&config).unwrap();
        let path = bin.clone().into_os_string();
        let ids = |found: &[Found]| {
            let ids = found.iter().map(|found| found.agent.id.clone());
            ids.collect::<Vec<_>>()
        };
        let (found_alone, problems) = found(Some(&config), &path);
        assert_eq!(ids(&found_alone), ["gemini", "goose"]);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(found_alone[0].program, bin.join("gemini"));

        let declared = r#"{"agents": {
            "mine": {"name": "Mine", "command": "mine", "args": ["acp"], "env": {"A": "1"},
                "login": [".mine/auth.json"]},
            "goose": {"command": "goose", "args": ["acp", "--quiet"]},
            "codex": {"command": "mine"},
            "Bad Id": {"command": "mine"},
            "escapes": {"command": "mine", "login": ["../.ssh"]},
            "absent": {"command": "nowhere"}}}"#;
        std::fs::write(config.join(FILE), declared).unwrap();
        let (all, problems) = found(Some(&config), &path);
        let mut names = ids(&all);
        names.sort();
        assert_eq!(names, ["gemini", "goose", "mine"]);
        let goose = all.iter().find(|found| found.agent.id == "goose").unwrap();
        assert_eq!(goose.agent.args, ["acp", "--quiet"], "the user's words win");
        assert_eq!(problems.len(), 4, "{problems:?}");
        std::fs::write(config.join(FILE), "{").unwrap();
        let (rest, problems) = found(Some(&config), &path);
        assert_eq!((rest.len(), problems.len()), (2, 1));
    }

    #[test]
    fn an_agent_s_home_holds_its_own_sign_in_alone() {
        let home = tempfile::tempdir().unwrap();
        for dir in [".gemini", ".config/gemini", ".ssh"] {
            std::fs::create_dir_all(home.path().join(dir)).unwrap();
        }
        let agent = known().find(|agent| agent.id == "gemini").unwrap();
        let places: Vec<PathBuf> = agent.links(home.path()).into_iter().map(|l| l.0).collect();
        assert_eq!(places, [Path::new(".gemini"), Path::new(".config/gemini")]);
        let named = Agent {
            login: vec![".gemini/key".into()],
            ..agent
        };
        assert!(named.links(home.path()).is_empty(), "it does not exist");
    }

    #[test]
    fn no_known_agent_takes_the_id_of_an_engine() {
        let mut ids: Vec<&str> = KNOWN.iter().map(|known| known.0).collect();
        assert!(ids.iter().all(|id| !RESERVED.contains(id)));
        let all = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all);
        assert!(KNOWN_ENV.iter().all(|(id, ..)| ids.contains(id)));
    }
}
