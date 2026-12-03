//! OpenCode (<https://opencode.ai>), the first ACP agent (DEV-ESC-69): the models of its
//! providers, local ones included, with termorcharness's kernel as its only tools.
//!
//! `opencode acp` starts a private server of its own (`serve --stdio --port 0`, on
//! 127.0.0.1) and translates ACP to its API: hence `loopback`. It reads neither `fs/*`
//! nor `terminal/*` of the client: its tools stay its own, and its configuration
//! ([`config`], passed by `OPENCODE_CONFIG_CONTENT`) takes every one of them away but
//! those of termorcharness's MCP server, `kernel_run_code` and `kernel_delegate`. A tool whose
//! last matching rule is `{resource: "*", effect: "deny"}` is not sent to the model
//! at all (`whollyDisabled` of its `tool.ts`), Code Mode's `execute` included.
//!
//! What 2.2.6 does with the configuration, as its contract test checks it:
//! - documents load in order (global folder, project, then `OPENCODE_CONFIG_CONTENT`,
//!   then only the machine's managed settings): the global `permissions` of every
//!   document are appended to each agent, then each document's own
//!   `agents.<id>.permissions`, so the rules a document gives an agent come after
//!   termorcharness's global ones. The project's configuration is not read
//!   (`OPENCODE_CONFIG_PROJECT_DISABLE`); termorcharness's agent and the hidden ones (title,
//!   summary, compaction) get termorcharness's rules as their own, after those of any other
//!   document; OpenCode's other agents (build, plan, general, explore) are removed;
//! - a built-in plugin appends its rules after the configuration's: `opencode.browser`
//!   adds `{skill, browser, deny}`, which leaves the `skill` tool to the model. The
//!   configuration removes that plugin;
//! - the `subagent` tool, which would start an agent, is refused like the others.
//!
//! Its login is its own (`opencode auth login`), kept in the agent's folder of the data
//! directory: `HOME` and every XDG folder are there, never the user's. Termorcharness installs
//! its validated release ([`release`]), lists and removes its providers' connections, and
//! opens its login in a terminal ([`SETUP`]), always with `--standalone`: without it, its
//! `auth` and `models` commands, and `acp --login` too, start a background service
//! (`opencode serve --service`) that outlives them, and `acp` refuses `--standalone`.
use crate::setup::{
    self, AgentAuth, AgentSetup, Archive, AuthProvider, ConfiguredProviders, Release,
};
use crate::{program_on_path, AcpAgent, AcpConfig, AgentEnv, MCP_SERVER};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use termorcharness_core::compat::validation::Contract;
use termorcharness_core::compat::Manifest;
use termorcharness_core::contract_source;
use termorcharness_core::engine_program::{self, ProgramChoice, Spec};

/// The version its contract test validated (`tests/opencode.rs`).
pub const OPENCODE_VERSION: &str = "2.2.6";

/// Program given by the tests, or by a user who keeps several versions.
pub const PROGRAM_ENV: &str = "TERMORCHARNESS_OPENCODE";

/// The agent termorcharness names `opencode`: never `codex` nor `claude` in its id, which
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

/// What termorcharness does for OpenCode outside its sessions. Never `--method
/// chatgpt-token-sharing` anywhere: termorcharness never spends the Codex CLI's login.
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

/// `TERMORCHARNESS_OPENCODE`, else the copy termorcharness installed in `data_dir`, else `opencode` along
/// the PATH of the login shell, accepted at [`OPENCODE_VERSION`] alone ([`AcpConfig::new`]):
/// what the contract test validates by default. The app (`programs/` of `termorcharness-host`) and
/// the CLI and the bench ([`on_machine`]) replace it with their choice.
pub fn program(data_dir: &Path) -> OsString {
    setup::resolve(
        std::env::var_os(PROGRAM_ENV),
        setup::installed(Some(&SETUP), data_dir),
        || program_on_path("opencode"),
    )
}

/// OpenCode to [`engine_program::choose`].
const SPEC: Spec<'static> = Spec {
    id: "opencode",
    name: "OpenCode",
    command: "opencode",
    validated: OPENCODE_VERSION,
};

/// The OpenCode programs of this machine: the first `opencode` along the PATH of the login
/// shell (the user's current CLI), the place termorcharness-host looks too (`Machine::OnPath`).
pub fn machine_programs() -> Vec<PathBuf> {
    let path = termorcharness_platform::shell_path::login_path();
    termorcharness_platform::shell_path::find_all(SETUP.command, &path)
        .into_iter()
        .take(1)
        .collect()
}

/// The OpenCode of the CLI and the bench, chosen as termorcharness-host chooses the app's (same
/// places, same rule, `termorcharness_core::engine_program`), with `manifest`, the one the app
/// would use (`termorcharness_core::compat::offline`): `TERMORCHARNESS_OPENCODE` first, whatever it is;
/// else the machine's `opencode` when its version is the validated one, or a newer one the
/// manifest neither refuses nor excludes (run unchecked); else termorcharness's copy of the
/// validated version in `data_dir`; else none. Runs `--version` of the programs it weighs,
/// in the agent's folder of `data_dir`, never the user's.
pub fn choose_program(data_dir: &Path, manifest: &Manifest) -> ProgramChoice {
    let named = std::env::var_os(PROGRAM_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let machine = match named {
        Some(_) => Vec::new(),
        None => machine_programs(),
    };
    let copy = release().map(|release| release.program(data_dir));
    engine_program::choose(&SPEC, named, machine, copy, manifest, |program| {
        read_version(program, data_dir)
    })
}

/// [`AcpConfig::new`] on the OpenCode [`choose_program`] chooses, at its version only: a
/// program replaced before its start is refused at `initialize`. The CLI and the bench then
/// journal the choice (`engine.opencode.program`).
pub fn on_machine(data_dir: &Path, manifest: &Manifest) -> (AcpConfig, ProgramChoice) {
    let choice = choose_program(data_dir, manifest);
    let config = AcpConfig::new(&OPENCODE, data_dir).with_program(
        choice.program.clone().into_os_string(),
        choice.accepted.clone(),
    );
    (config, choice)
}

/// `<program> --version` (`opencode v2.2.6`) with the agent's own environment, as
/// « Réglages » reads it; `None` when it does not answer.
fn read_version(program: &Path, data_dir: &Path) -> Option<String> {
    AcpConfig::new(&OPENCODE, data_dir)
        .with_program(program.as_os_str().to_owned(), Vec::new())
        .installed_version()
        .ok()
        .flatten()
}

/// The model-free suite that validates an installed OpenCode (`tests/opencode.rs`), and the
/// sources a local result of it holds for: termorcharness-host records and reads such results, the
/// CLI reads them (`termorcharness_core::compat::validation`), with this one digest. The
/// native modules count only in a build that compiles them (feature `agy`).
pub static CONTRACT: Contract = Contract::new(
    "termorcharness-engine-acp",
    "opencode",
    "TERMORCHARNESS_OPENCODE_CONTRACT_VERSION",
    &[
        contract_source!("src/bridge/fifo.rs"),
        contract_source!("src/bridge/mod.rs"),
        contract_source!("src/catalog.rs"),
        contract_source!("src/check.rs"),
        contract_source!("src/client.rs"),
        contract_source!("src/engine/mod.rs"),
        contract_source!("src/engine/tests.rs"),
        contract_source!("src/engine/turn.rs"),
        contract_source!("src/lib.rs"),
        contract_source!("src/mcp.rs"),
        #[cfg(feature = "agy")]
        contract_source!("src/native/agy.rs"),
        #[cfg(feature = "agy")]
        contract_source!("src/native/mod.rs"),
        #[cfg(feature = "agy")]
        contract_source!("src/native/permission.rs"),
        #[cfg(feature = "agy")]
        contract_source!("src/native/tree.rs"),
        #[cfg(feature = "agy")]
        contract_source!("src/native/turn.rs"),
        contract_source!("src/opencode.rs"),
        contract_source!("src/rpc.rs"),
        contract_source!("src/setup.rs"),
        contract_source!("tests/opencode.rs"),
        contract_source!("Cargo.toml"),
    ],
);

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

/// The rules of every agent: everything refused, then termorcharness's MCP server allowed. Its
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

/// `OPENCODE_CONFIG_CONTENT`: termorcharness's agent by default, nothing of OpenCode's own
/// tools, no sharing, no update, no snapshot (a git of its own over the task's folder),
/// no language server nor formatter. Each agent kept gets termorcharness's rules as its own
/// too: they come after those of the agent's folder (`xdg/config/opencode`), loaded
/// before this document.
pub fn config() -> Value {
    let mut agents = serde_json::Map::new();
    agents.insert(
        "termorcharness".into(),
        json!({
            "mode": "primary",
            "description": "termorcharness: every action goes through the kernel",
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
        "default_agent": "termorcharness",
        "agents": agents,
    })
}

/// The machine's local ports its configuration names (`opencode.json` and `opencode.jsonc`
/// in `xdg/config/opencode` of `work_dir`, both read as OpenCode reads them): each
/// provider whose `settings.baseURL` is on `127.0.0.1` or `localhost`, a model server of
/// the user's (Ollama, LM Studio). Under the engine sandbox on Linux OpenCode has a
/// network namespace of its own: only these ports of the machine reach it there. A file
/// that cannot be read names none.
pub fn local_ports(work_dir: &Path) -> Vec<u16> {
    let folder = work_dir.join("xdg/config/opencode");
    let mut ports: Vec<u16> = ["opencode.json", "opencode.jsonc"]
        .iter()
        .filter_map(|name| std::fs::read_to_string(folder.join(name)).ok())
        .filter_map(|text| serde_json::from_str::<Value>(&without_jsonc(&text)?).ok())
        .flat_map(|document| {
            document["providers"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(_, provider)| provider["settings"]["baseURL"].as_str())
                .filter_map(loopback_port)
                .collect::<Vec<_>>()
        })
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// `text` without what JSONC adds to JSON: `//` comments (to the end of the line, `\n` or a
/// lone `\r`) and `/* */` ones outside strings, and a comma before a closing `}` or `]`.
/// Plain JSON comes back as it was; a `/*` never closed is no document (`None`).
fn without_jsonc(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for c in chars.by_ref() {
                    if c == '\n' || c == '\r' {
                        out.push(c);
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let (mut last, mut closed) = ('\0', false);
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        closed = true;
                        break;
                    }
                    last = c;
                }
                if !closed {
                    return None;
                }
                out.push(' ');
            }
            (c @ ('}' | ']'), _) => {
                // A trailing comma: the last character kept before this one, spaces aside.
                let kept = out.trim_end().len();
                if out[..kept].ends_with(',') {
                    out.truncate(kept - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    Some(out)
}

/// The port of `url` when its host is `127.0.0.1` or `localhost`, the scheme's own when it
/// names none. The launcher forwards a port to the namespace's `127.0.0.1` alone: a
/// provider on `[::1]` or another loopback address (`127.0.0.2`) is not forwarded, since
/// that port of `127.0.0.1` may be another service; it stays unreachable under the Linux
/// engine sandbox. Port 0, or one that does not read as a port, is no port.
fn loopback_port(url: &str) -> Option<u16> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if host != "127.0.0.1" && !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let port = match port {
        Some(port) => port.parse().ok()?,
        None => match scheme.to_ascii_lowercase().as_str() {
            "http" => 80,
            "https" => 443,
            _ => return None,
        },
    };
    (port != 0).then_some(port)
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
        // Neither `opencode.json`, `.opencode/` nor `AGENTS.md` of the project: termorcharness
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
        assert_eq!(config["default_agent"], "termorcharness");
        for id in ["termorcharness", "title", "summary", "compaction"] {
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
        // The ambient variable cannot override the profile's stored login.
        std::env::set_var("OPENCODE_AUTH_CONTENT", "{}");
        let config = AcpConfig::new(&OPENCODE, dir.path());
        let command = config.command().unwrap();
        let envs: std::collections::HashMap<_, _> = command.get_envs().collect();
        assert!(!envs.contains_key(std::ffi::OsStr::new("OPENCODE_AUTH_CONTENT")));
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

    /// The CLI and the bench choose OpenCode by the app's rule, with the manifest it would
    /// use: the machine's latest version, unchecked; never an older or a refused one.
    #[cfg(unix)]
    #[test]
    fn the_machines_latest_opencode_runs_unless_the_manifest_refuses_it() {
        use termorcharness_core::compat::Status;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let fake = |name: &str, version: &str| {
            let path = dir.path().join(name);
            crate::executable_fixture::write(
                &path,
                format!("#!/bin/sh\necho 'opencode v{version}'\n"),
                0o755,
            );
            path
        };
        let latest = fake("opencode", "2.2.9");
        let older = fake("older", "2.2.5");
        let copy = dir.path().join("copy");
        std::fs::write(&copy, "").unwrap();
        let choose = |named: Option<PathBuf>, machine: Vec<PathBuf>, manifest: &Manifest| {
            engine_program::choose(&SPEC, named, machine, Some(copy.clone()), manifest, |p| {
                read_version(p, &data)
            })
        };
        let embedded = Manifest::embedded();
        // Newer than the validated version: it runs at its own version alone, unchecked.
        let choice = choose(None, vec![latest.clone()], &embedded);
        assert_eq!(
            (
                choice.source,
                &choice.program,
                &choice.accepted,
                choice.status
            ),
            (
                "machine",
                &latest,
                &vec!["2.2.9".to_owned()],
                Some(Status::Unknown)
            )
        );
        let journal = choice.journal();
        assert_eq!(
            (&journal["status"], &journal["locallyValidated"]),
            (&json!("unknown"), &json!(false))
        );
        // Older: termorcharness's copy of the validated version.
        let choice = choose(None, vec![older.clone()], &embedded);
        assert_eq!(
            (choice.source, &choice.program, &choice.accepted),
            ("termorcharness", &copy, &vec![OPENCODE_VERSION.to_owned()])
        );
        assert_eq!(choice.journal()["machine"]["version"], "2.2.5");
        // Refused by the manifest in use: passed over, and its message says why.
        let refusing = Manifest::parse(
            json!({ "version": 2, "compatibility": [{ "engine": "opencode",
                "termorcharnessRange": ">=0.0.0", "ranges": [{ "range": "=2.2.9", "status": "broken" }] }] })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let choice = choose(None, vec![latest.clone()], &refusing);
        assert_eq!((choice.source, &choice.program), ("termorcharness", &copy));
        let seen = choice.machine.unwrap();
        assert_eq!(seen.status, Status::Broken);
        assert!(seen.message.unwrap().contains("connu pour ne pas marcher"));
        // Validated on this machine by its local contract result: `supported`, said so.
        let mut validated = Manifest::embedded();
        validated.set_local_versions(vec![("opencode".into(), "2.2.9".into())]);
        let choice = choose(None, vec![latest.clone()], &validated);
        assert_eq!(
            (choice.status, choice.local, &choice.accepted),
            (Some(Status::Supported), true, &vec!["2.2.9".to_owned()])
        );
        assert_eq!(choice.journal()["locallyValidated"], true);
        // `TERMORCHARNESS_OPENCODE` comes first; older, the engine accepts the validated one alone.
        let choice = choose(Some(older.clone()), vec![latest], &embedded);
        assert_eq!(
            (choice.named, &choice.program, &choice.accepted),
            (true, &older, &vec![OPENCODE_VERSION.to_owned()])
        );
    }

    /// The local model servers of its configuration are the machine's ports it reaches
    /// under the engine sandbox; a remote one, or a configuration it cannot read, adds none.
    #[test]
    fn the_local_providers_of_its_configuration_name_the_ports_it_reaches() {
        let dir = tempfile::tempdir().unwrap();
        assert!(local_ports(dir.path()).is_empty());
        let folder = dir.path().join("xdg/config/opencode");
        std::fs::create_dir_all(&folder).unwrap();
        let provider = |url: &str| json!({ "settings": { "baseURL": url } });
        let document = json!({ "providers": {
            "ollama": provider("http://localhost:11434/v1"),
            "lmstudio": provider("http://127.0.0.1:1234/v1"),
            "plain": provider("http://127.0.0.1/v1"),
            "again": provider("http://127.0.0.1:1234/other"),
            "remote": provider("https://api.example.com:8443/v1"),
            "lan": provider("http://192.168.1.2:11434"),
            "none": { "settings": {} },
            // Forwarded to the namespace's 127.0.0.1 alone: another loopback form is not.
            "v6": provider("http://[::1]:8080"),
            "other-loopback": provider("http://127.0.0.2:8081"),
            // Never a port the launcher would refuse, which would block the start.
            "zero": provider("http://127.0.0.1:0/v1"),
            "garbled": provider("http://localhost:11434x/v1"),
            "too-big": provider("http://localhost:70000"),
        } });
        std::fs::write(folder.join("opencode.json"), document.to_string()).unwrap();
        assert_eq!(local_ports(dir.path()), [80, 1234, 11434]);
        std::fs::write(folder.join("opencode.json"), "{ \"providers\": ").unwrap();
        assert!(local_ports(dir.path()).is_empty());
        // `opencode.jsonc` too, comments and trailing commas included.
        std::fs::write(
            folder.join("opencode.jsonc"),
            r#"{
              // A local model server.
              "providers": {
                "ollama": { "settings": { "baseURL": "http://localhost:11434/v1", }, },
                /* "lm": { "settings": { "baseURL": "http://127.0.0.1:1234" } }, */
                "note": { "name": "a // not a comment, nor /* this */", "settings": {
                  "baseURL": "http://127.0.0.1:5000" } },
              },
            }"#,
        )
        .unwrap();
        assert_eq!(local_ports(dir.path()), [5000, 11434]);
        // An unclosed comment after a whole object: that file names no port.
        std::fs::write(
            folder.join("opencode.jsonc"),
            r#"{ "providers": { "x": { "settings": { "baseURL": "http://127.0.0.1:7000" } } } } /*"#,
        )
        .unwrap();
        assert!(local_ports(dir.path()).is_empty());
    }

    #[test]
    fn jsonc_comes_back_as_json_and_json_as_it_was() {
        let plain = r#"{"a": ["x // y", "\"/*\""], "b": {}}"#;
        assert_eq!(without_jsonc(plain).as_deref(), Some(plain));
        let jsonc = "{\n  // c\n  \"a\": [1, 2, ], /* d */ \"b\": {\"c\": 3,\n},\n}";
        let value: Value = serde_json::from_str(&without_jsonc(jsonc).unwrap()).unwrap();
        assert_eq!(value, json!({ "a": [1, 2], "b": { "c": 3 } }));
        // A lone carriage return ends a line comment: the next line is read.
        let classic = "{\"a\": 1, // c\r\"b\": 2}";
        let value: Value = serde_json::from_str(&without_jsonc(classic).unwrap()).unwrap();
        assert_eq!(value, json!({ "a": 1, "b": 2 }));
        // A comment never closed is no document, whatever came before it.
        assert_eq!(without_jsonc("{\"a\": 1} /* never closed"), None);
    }

    #[test]
    fn the_providers_of_its_configuration_are_read_from_its_models() {
        let listed = b"ollama/qwen3:8b\nopencode/big-pickle\nollama/llama4\nanthropic/claude-x\n\nnot a model\n--flag/x\nlocal/\n";
        assert_eq!(configured_providers(listed), ["ollama", "anthropic"]);
        assert!(configured_providers(b"").is_empty());
    }
}
