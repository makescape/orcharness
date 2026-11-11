//! OpenCode (<https://opencode.ai>), the first ACP agent (DEV-ESC-69): the models of its
//! providers, local ones included, with escape's kernel as its only tools.
//!
//! `opencode acp` starts a private server of its own (`serve --stdio --port 0`, on
//! 127.0.0.1) and translates ACP to its API: hence `loopback`. It reads neither `fs/*`
//! nor `terminal/*` of the client: its tools stay its own, and its configuration
//! ([`config`], passed by `OPENCODE_CONFIG_CONTENT`) takes every one of them away but
//! those of escape's MCP server, `kernel_run_code` and `kernel_delegate`. A tool whose
//! last matching rule is `{resource: "*", effect: "deny"}` is not sent to the model
//! at all (`whollyDisabled` of its `tool.ts`), Code Mode's `execute` included.
//!
//! What 2.2.6 does with the configuration, as its contract test checks it:
//! - documents load in order (global folder, project, then `OPENCODE_CONFIG_CONTENT`,
//!   then only the machine's managed settings): the global `permissions` of every
//!   document are appended to each agent, then each document's own
//!   `agents.<id>.permissions`, so the rules a document gives an agent come after
//!   escape's global ones. The project's configuration is not read
//!   (`OPENCODE_CONFIG_PROJECT_DISABLE`); escape's agent and the hidden ones (title,
//!   summary, compaction) get escape's rules as their own, after those of any other
//!   document; OpenCode's other agents (build, plan, general, explore) are removed;
//! - a built-in plugin appends its rules after the configuration's: `opencode.browser`
//!   adds `{skill, browser, deny}`, which leaves the `skill` tool to the model. The
//!   configuration removes that plugin;
//! - the `subagent` tool, which would start an agent, is refused like the others.
//!
//! Its login is its own (`opencode auth login`), kept in the agent's folder of the data
//! directory: `HOME` and every XDG folder are there, never the user's. Escape installs
//! its validated release ([`release`]), lists and removes its providers' connections, and
//! opens its login in a terminal ([`SETUP`]), always with `--standalone`: without it, its
//! `auth` and `models` commands, and `acp --login` too, start a background service
//! (`opencode serve --service`) that outlives them, and `acp` refuses `--standalone`.
use crate::setup::{
    self, AgentAuth, AgentSetup, Archive, AuthProvider, ConfiguredProviders, Release,
};
use crate::{program_on_path, AcpAgent, AgentEnv, MCP_SERVER};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::Path;

/// The version its contract test validated (`tests/opencode.rs`).
pub const OPENCODE_VERSION: &str = "2.2.6";

/// Program given by the tests, or by a user who keeps several versions.
pub const PROGRAM_ENV: &str = "ESCAPE_OPENCODE";

/// The agent escape names `opencode`: never `codex` nor `claude` in its id, which
/// Activité matches by `contains`.
pub const OPENCODE: AcpAgent = AcpAgent {
    id: "opencode",
    name: "OpenCode",
    logo: "opencode",
    program,
    args: &["acp"],
    agent_name: "OpenCode",
    version: OPENCODE_VERSION,
    env,
    loopback: true,
    setup: Some(&SETUP),
};

/// What escape does for OpenCode outside its sessions. Never `--method
/// chatgpt-token-sharing` anywhere: escape never spends the Codex CLI's login.
pub const SETUP: AgentSetup = AgentSetup {
    command: "opencode",
    program_env: PROGRAM_ENV,
    release,
    version_args: &["--version"],
    auth: AgentAuth {
        list: &["auth", "list", "--standalone", "--format", "json"],
        parse: parse_providers,
        login: &["auth", "login", "--standalone"],
        logout: logout_args,
        configured: Some(ConfiguredProviders {
            list: &["models", "--standalone"],
            parse: configured_providers,
            file: "xdg/config/opencode/opencode.json",
        }),
    },
};

/// Where its releases are published.
const RELEASES: &str = "https://github.com/anomalyco/opencode/releases/download";

/// sha256 of the official packages of [`OPENCODE_VERSION`], as its release publishes them
/// (`SHA256SUMS`): one archive per machine, its only entry the `opencode` program. None
/// for Windows, where ACP agents are refused.
const PACKAGES: [(&str, &str, &str, Archive, &str); 4] = [
    (
        "macos",
        "aarch64",
        "darwin-arm64",
        Archive::Zip,
        "15491608f6b0bc4debe5eac35eab629a2b07ea9a1fbac68ad53bcea59fcc4b45",
    ),
    (
        "macos",
        "x86_64",
        "darwin-x64",
        Archive::Zip,
        "b2962dc445d873df56ae7d3ba7e66502b046bbc4dafa820eca18d0303a98a29c",
    ),
    (
        "linux",
        "aarch64",
        "linux-arm64",
        Archive::TarGz,
        "f2d27600c367e45057d6a16f6a5c2aa8d77b41a9b10d4bc3d849c2f88870e944",
    ),
    (
        "linux",
        "x86_64",
        "linux-x64",
        Archive::TarGz,
        "08bb21d6326ce740d91cce7ebe88a6536933f6e1e30353b91a06b01f25da306c",
    ),
];

/// The package of `os` and `arch` (`std::env::consts`).
pub fn release_for(os: &str, arch: &str) -> Option<Release> {
    let (.., target, archive, sha256) =
        PACKAGES.iter().find(|(o, a, ..)| *o == os && *a == arch)?;
    let extension = match archive {
        Archive::Zip => "zip",
        Archive::TarGz => "tar.gz",
    };
    Some(Release {
        agent: OPENCODE.id,
        name: format!("{OPENCODE_VERSION}-{target}"),
        url: format!("{RELEASES}/v{OPENCODE_VERSION}/opencode-{target}.{extension}"),
        sha256,
        archive: *archive,
        binary: "opencode",
    })
}

/// The package of this machine.
pub fn release() -> Option<Release> {
    release_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// `ESCAPE_OPENCODE`, else the copy escape installed in `data_dir`, else `opencode` along
/// the PATH of the login shell: the program of the CLI and the bench, where another version
/// than [`OPENCODE_VERSION`] is refused at `initialize`. The app chooses its own
/// (`programs/` of `escape-host`): the machine's when its compatibility manifest says that
/// version is supported, whose configuration the contract test checked the same way.
pub fn program(data_dir: &Path) -> OsString {
    setup::resolve(
        std::env::var_os(PROGRAM_ENV),
        setup::installed(Some(&SETUP), data_dir),
        || program_on_path("opencode"),
    )
}

/// `auth list --format json`: `[{"id", "name", "connections": [{"type", "id", "label",
/// "method"}]}]`, no secret in it; other fields are ignored.
pub fn parse_providers(bytes: &[u8]) -> Result<Vec<AuthProvider>, String> {
    serde_json::from_slice(bytes)
        .map_err(|e| format!("liste des connexions d’OpenCode illisible : {e}"))
}

/// `models --standalone`: one `provider/model` per line, the providers it reaches. Not
/// `opencode` (OpenCode Zen): its free models refuse every request without a connection
/// (« Free usage limit reached », measured on 2.2.6 the 08/11/2026), so only a connection
/// makes it usable, and `auth list` shows it then.
pub fn configured_providers(bytes: &[u8]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for line in String::from_utf8_lossy(bytes).lines() {
        let Some((provider, model)) = line.trim().split_once('/') else {
            continue;
        };
        let usable = !model.is_empty() && provider != "opencode" && setup::valid_id(provider);
        if usable && !ids.iter().any(|id| id == provider) {
            ids.push(provider.to_owned());
        }
    }
    ids
}

fn logout_args(provider: &str, credential: &str) -> Vec<String> {
    ["auth", "logout", "--standalone", provider, credential]
        .map(str::to_owned)
        .to_vec()
}

/// The rules of every agent: everything refused, then escape's MCP server allowed. Its
/// tools are named `<server>_<tool>`.
pub fn permissions() -> Value {
    json!([
        { "action": "*", "resource": "*", "effect": "deny" },
        { "action": format!("{MCP_SERVER}_*"), "resource": "*", "effect": "allow" },
    ])
}

/// OpenCode's own agents a session could switch to, or that its `subagent` tool starts:
/// removed. Its hidden agents stay, which name and compact the session.
pub const REMOVED_AGENTS: &[&str] = &["build", "plan", "general", "explore"];
pub const HIDDEN_AGENTS: &[&str] = &["title", "summary", "compaction"];

/// `OPENCODE_CONFIG_CONTENT`: escape's agent by default, nothing of OpenCode's own
/// tools, no sharing, no update, no snapshot (a git of its own over the task's folder),
/// no language server nor formatter. Each agent kept gets escape's rules as its own
/// too: they come after those of the agent's folder (`xdg/config/opencode`), loaded
/// before this document.
pub fn config() -> Value {
    let mut agents = serde_json::Map::new();
    agents.insert(
        "escape".into(),
        json!({
            "mode": "primary",
            "description": "escape: every action goes through the kernel",
            "permissions": permissions(),
        }),
    );
    for id in REMOVED_AGENTS {
        agents.insert((*id).into(), json!({ "disabled": true }));
    }
    for id in HIDDEN_AGENTS {
        agents.insert((*id).into(), json!({ "permissions": permissions() }));
    }
    json!({
        "update": "disable",
        "share": "disabled",
        "snapshots": false,
        "lsp": false,
        "formatter": false,
        "plugins": ["-opencode.browser"],
        "permissions": permissions(),
        "default_agent": "escape",
        "agents": agents,
    })
}

/// Its folders under `work_dir`, the agent's folder of the data directory: `HOME`,
/// configuration (`xdg/config/opencode/opencode.json`, where its providers may be
/// declared), login and database (`xdg/data/opencode`), state and cache.
pub fn env(work_dir: &Path) -> std::io::Result<AgentEnv> {
    let folder = |name: &str| -> std::io::Result<OsString> {
        let path = work_dir.join(name);
        std::fs::create_dir_all(&path)?;
        Ok(path.into_os_string())
    };
    Ok(vec![
        ("HOME".into(), folder("home")?),
        ("XDG_CONFIG_HOME".into(), folder("xdg/config")?),
        ("XDG_DATA_HOME".into(), folder("xdg/data")?),
        ("XDG_STATE_HOME".into(), folder("xdg/state")?),
        ("XDG_CACHE_HOME".into(), folder("xdg/cache")?),
        // Its `$TMPDIR/opencode` would otherwise be the one of the user's OpenCode.
        ("TMPDIR".into(), folder("tmp")?),
        (
            "OPENCODE_CONFIG_CONTENT".into(),
            config().to_string().into(),
        ),
        // Neither `opencode.json`, `.opencode/` nor `AGENTS.md` of the project: escape
        // gives the rules itself, and a project could reopen a tool for an agent.
        ("OPENCODE_CONFIG_PROJECT_DISABLE".into(), "1".into()),
        // Nor the skills of `.claude/`, read without the trust of DEV-ESC-62.
        ("OPENCODE_DISABLE_CLAUDE_CODE".into(), "1".into()),
        // Nothing reads the changes of the folder: its tools are gone.
        ("OPENCODE_DISABLE_FILEWATCHER".into(), "1".into()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AcpConfig;

    #[test]
    fn opencode_is_an_agent_of_the_registry_named_apart_from_the_other_engines() {
        let agent = crate::agent("opencode").unwrap();
        assert_eq!((agent.agent_name, agent.version), ("OpenCode", "2.2.6"));
        assert_eq!(agent.args, ["acp"]);
        assert!(agent.loopback);
        assert!(!agent.id.contains("codex") && !agent.id.contains("claude"));
    }

    #[test]
    fn each_machine_gets_its_package_of_the_validated_version() {
        let mac = release_for("macos", "aarch64").unwrap();
        assert_eq!(
            mac.url,
            format!("{RELEASES}/v2.2.6/opencode-darwin-arm64.zip")
        );
        assert!(mac.url.starts_with("https://"));
        assert_eq!((mac.archive, mac.binary), (Archive::Zip, "opencode"));
        assert_eq!(mac.name, "2.2.6-darwin-arm64");
        assert_eq!(
            mac.program(Path::new("/data")),
            Path::new("/data/runtime/opencode/2.2.6-darwin-arm64/opencode")
        );
        let intel = release_for("macos", "x86_64").unwrap();
        assert!(intel.url.ends_with("/opencode-darwin-x64.zip"));
        let linux = release_for("linux", "x86_64").unwrap();
        assert!(
            linux.url.ends_with("/opencode-linux-x64.tar.gz"),
            "{}",
            linux.url
        );
        assert_eq!(linux.archive, Archive::TarGz);
        let arm = release_for("linux", "aarch64").unwrap();
        assert!(arm.url.ends_with("/opencode-linux-arm64.tar.gz"));
        assert_eq!(release_for("windows", "x86_64"), None);
        for (.., sha256) in PACKAGES {
            assert_eq!(sha256.len(), 64);
            assert!(sha256.chars().all(|c| c.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn the_installed_copy_replaces_the_one_of_the_path() {
        let Some(release) = release() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(setup::installed(Some(&SETUP), dir.path()), None);
        let binary = release.program(dir.path());
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, "").unwrap();
        assert_eq!(setup::installed(Some(&SETUP), dir.path()), Some(binary));
    }

    #[test]
    fn the_list_of_connections_is_read_and_unknown_fields_ignored() {
        let listed = br#"[{"id":"anthropic","name":"Anthropic","extra":1,"connections":[{"type":"credential","id":"cred_01","label":"Anthropic","method":"key","new":true}]},{"id":"openai","name":"OpenAI"}]"#;
        let providers = parse_providers(listed).unwrap();
        assert_eq!(providers.len(), 2);
        let connection = &providers[0].connections[0];
        assert_eq!(
            (
                connection.id.as_str(),
                connection.method.as_deref(),
                connection.kind.as_deref()
            ),
            ("cred_01", Some("key"), Some("credential"))
        );
        assert!(providers[1].connections.is_empty());
        assert_eq!(parse_providers(b"[]").unwrap(), Vec::new());
        assert!(parse_providers(b"Error: no")
            .unwrap_err()
            .contains("illisible"));
        // The window gets `kind`, not OpenCode's `type`.
        let sent = serde_json::to_value(connection).unwrap();
        assert_eq!(sent["kind"], "credential");
        assert!(sent.get("type").is_none());
    }

    #[test]
    fn every_command_stays_standalone_and_never_borrows_the_codex_login() {
        let auth = &SETUP.auth;
        for args in [auth.list, auth.login] {
            assert!(args.contains(&"--standalone"), "{args:?}");
        }
        assert_eq!(
            logout_args("anthropic", "cred_1"),
            ["auth", "logout", "--standalone", "anthropic", "cred_1"]
        );
        let all = format!(
            "{:?} {:?} {:?}",
            auth.list,
            auth.login,
            logout_args("a", "b")
        );
        assert!(
            !all.contains("token-sharing") && !all.contains("acp"),
            "{all}"
        );
    }

    #[test]
    fn every_tool_is_refused_but_those_of_the_kernel() {
        let config = config();
        let rules = |value: &Value| {
            value
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    format!(
                        "{} {} {}",
                        r["action"].as_str().unwrap(),
                        r["resource"].as_str().unwrap(),
                        r["effect"].as_str().unwrap()
                    )
                })
                .collect::<Vec<_>>()
        };
        let expected = ["* * deny", "kernel_* * allow"];
        assert_eq!(rules(&config["permissions"]), expected);
        assert_eq!(config["default_agent"], "escape");
        for id in ["escape", "title", "summary", "compaction"] {
            assert_eq!(
                rules(&config["agents"][id]["permissions"]),
                expected,
                "{id}"
            );
        }
        for id in ["build", "plan", "general", "explore"] {
            assert_eq!(config["agents"][id], json!({ "disabled": true }), "{id}");
        }
        assert_eq!(config["plugins"], json!(["-opencode.browser"]));
        assert_eq!(config["share"], "disabled");
    }

    #[test]
    fn its_folders_are_in_the_data_directory_and_inherited_variables_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        // Removed whatever their value, like any variable of an engine or of escape.
        std::env::set_var("OPENCODE_AUTH_CONTENT", "{}");
        let config = AcpConfig::new(&OPENCODE, dir.path());
        let command = config.command().unwrap();
        let envs: std::collections::HashMap<_, _> = command.get_envs().collect();
        assert_eq!(
            envs.get(std::ffi::OsStr::new("OPENCODE_AUTH_CONTENT")),
            Some(&None)
        );
        let work = dir.path().join("acp/opencode");
        for (key, folder) in [
            ("HOME", "home"),
            ("XDG_CONFIG_HOME", "xdg/config"),
            ("XDG_DATA_HOME", "xdg/data"),
            ("XDG_STATE_HOME", "xdg/state"),
            ("XDG_CACHE_HOME", "xdg/cache"),
            ("TMPDIR", "tmp"),
        ] {
            let value = envs[std::ffi::OsStr::new(key)].unwrap();
            assert_eq!(Path::new(value), work.join(folder), "{key}");
            assert!(work.join(folder).is_dir());
        }
        let content = envs[std::ffi::OsStr::new("OPENCODE_CONFIG_CONTENT")].unwrap();
        let content: Value = serde_json::from_str(content.to_str().unwrap()).unwrap();
        assert_eq!(content, super::config());
        assert_eq!(
            envs[std::ffi::OsStr::new("OPENCODE_CONFIG_PROJECT_DISABLE")],
            Some(std::ffi::OsStr::new("1"))
        );
    }

    #[test]
    fn the_providers_of_its_configuration_are_read_from_its_models() {
        let listed = b"ollama/qwen3:8b\nopencode/big-pickle\nollama/llama4\nanthropic/claude-x\n\nnot a model\n--flag/x\nlocal/\n";
        assert_eq!(configured_providers(listed), ["ollama", "anthropic"]);
        assert!(configured_providers(b"").is_empty());
    }
}
