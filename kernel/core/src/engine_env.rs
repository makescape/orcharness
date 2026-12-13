//! What of orcharness's own environment an engine process never gets (DEV-ESC-97):
//! the variables that make its launcher load code orcharness did not choose. Codex,
//! Claude Code and ACP agents installed by npm, pnpm or Bun start through `node`
//! or a Bun executable, and a terminal may hand orcharness a `NODE_OPTIONS` that
//! preloads a file of its own (cmux: `--require` of a file under `/var/folders`).
//! Under the engine sandbox that file is unreadable and the engine dies at
//! start; outside it, the engine would run code that is neither its own nor
//! orcharness's. Each engine crate applies [`withhold`] to every process of an
//! engine it starts, whatever the mode; the harness journals the names with
//! `turn.started` (`engineEnvWithheld`), never a value.
use std::ffi::{OsStr, OsString};
use std::process::Command;

/// Withheld whatever their value: each one loads code or data into the
/// launcher, or changes where it finds its modules.
const WITHHELD: [&str; 14] = [
    // Node: module lookup, preloads of a REPL, ICU data, compile cache and
    // coverage directories, the IPC channel of a Node parent, symlinked modules.
    "NODE_PATH",
    "NODE_REPL_EXTERNAL_MODULE",
    "NODE_ICU_DATA",
    "NODE_COMPILE_CACHE",
    "NODE_V8_COVERAGE",
    "NODE_CHANNEL_FD",
    "NODE_CHANNEL_SERIALIZATION_MODE",
    "NODE_PRESERVE_SYMLINKS",
    "NODE_REDIRECT_WARNINGS",
    // Bun: extra arguments of every Bun executable (`--preload`), and the
    // switch that turns a compiled one (Claude Code, OpenCode) into the Bun CLI.
    "BUN_OPTIONS",
    "BUN_BE_BUN",
    // The dynamic loader: a library injected into every process.
    "LD_PRELOAD",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
];

/// `NODE_OPTIONS` passes only when every option in it is one of these: they size
/// memory, shape diagnostics or pick a certificate store, and load no code nor
/// file. Anything else (`--require`, `--import`, `--loader`, `--inspect`,
/// `--env-file`, `--openssl-config`, a short flag, a quoted value) withholds the
/// whole variable.
const NODE_OPTIONS_ALLOWED: [&str; 14] = [
    "--max-old-space-size",
    "--max-semi-space-size",
    "--stack-trace-limit",
    "--enable-source-maps",
    "--no-warnings",
    "--no-deprecation",
    "--trace-warnings",
    "--trace-deprecation",
    "--trace-uncaught",
    "--unhandled-rejections",
    "--dns-result-order",
    "--use-openssl-ca",
    "--use-bundled-ca",
    "--use-system-ca",
];

/// Whether an engine may get `name` set to `value`.
pub fn passes(name: &OsStr, value: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return true;
    };
    // Windows matches names whatever their case.
    let upper;
    let name = if cfg!(windows) {
        upper = name.to_ascii_uppercase();
        upper.as_str()
    } else {
        name
    };
    if WITHHELD.contains(&name) {
        return false;
    }
    if name == "NODE_OPTIONS" {
        return value.to_str().is_some_and(safe_node_options);
    }
    true
}

fn safe_node_options(options: &str) -> bool {
    options.split_whitespace().all(|option| {
        let name = option.split_once('=').map_or(option, |(name, _)| name);
        !option.contains(['"', '\'', '\\']) && NODE_OPTIONS_ALLOWED.contains(&name)
    })
}

/// The names of `vars` an engine does not get, sorted.
pub fn withheld_from<I>(vars: I) -> Vec<String>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let mut names: Vec<String> = vars
        .into_iter()
        .filter(|(name, value)| !passes(name, value))
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The names of this process's variables an engine does not get.
pub fn withheld() -> Vec<String> {
    withheld_from(std::env::vars_os())
}

/// Removes from `command` the variables of this process an engine does not get;
/// returns their names.
pub fn withhold(command: &mut Command) -> Vec<String> {
    let names = withheld();
    for name in &names {
        command.env_remove(name);
    }
    names
}

/// A secret an engine gets in its environment (an API key of its instance): never in
/// `Debug`, never in an error, overwritten when dropped. The host resolves it from its
/// vault; the harness only masks it ([`crate::Harness::add_known_secrets`]).
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    /// Takes ownership of a secret string for masking and removal when dropped.
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// The value itself, for the engine's environment and the masking only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretValue({} bytes)", self.0.len())
    }
}

impl Drop for SecretValue {
    /// Best effort: the bytes are zeroed before the allocation is given back.
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.fill(0);
        std::hint::black_box(&mut bytes);
    }
}

/// Variables an engine gets on top of its cleaned environment, set last, after
/// [`withhold`] and the engine's own stripping: an instance's API key. `Debug` shows
/// the names only.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretEnv(Vec<(String, SecretValue)>);

impl std::fmt::Debug for SecretEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SecretEnv").field(&self.names()).finish()
    }
}

impl SecretEnv {
    /// Takes ownership of the secret variable assignments for an engine launch.
    pub fn new(vars: Vec<(String, SecretValue)>) -> Self {
        Self(vars)
    }

    /// Whether the environment contributes no secret assignments.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the variable names without exposing the assigned values.
    pub fn names(&self) -> Vec<&str> {
        self.0.iter().map(|(name, _)| name.as_str()).collect()
    }

    /// The values, for the masking of the task they serve.
    pub fn values(&self) -> impl Iterator<Item = &SecretValue> {
        self.0.iter().map(|(_, value)| value)
    }

    /// Sets each variable on `command` when its name is in `allowed` and an engine may
    /// get it ([`passes`]); otherwise nothing is set and the error names the variable,
    /// never its value.
    pub fn apply(&self, command: &mut Command, allowed: &[&str]) -> Result<(), String> {
        for (name, value) in &self.0 {
            let empty = value.expose().is_empty();
            if empty
                || !allowed.contains(&name.as_str())
                || !passes(name.as_ref(), value.expose().as_ref())
            {
                return Err(format!("variable {name} refused for this engine"));
            }
        }
        for (name, value) in &self.0 {
            command.env(name, value.expose());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_env_shows_its_names_never_its_values() {
        let env = SecretEnv::new(vec![(
            "ANTHROPIC_API_KEY".into(),
            SecretValue::new("fake-key-0123456789".into()),
        )]);
        let shown = format!("{env:?} {:?}", env.values().next().unwrap());
        assert!(shown.contains("ANTHROPIC_API_KEY"));
        assert!(!shown.contains("fake-key"), "{shown}");
        let mut command = Command::new("engine");
        assert!(env.apply(&mut command, &["OPENAI_API_KEY"]).is_err());
        assert_eq!(command.get_envs().count(), 0, "nothing set when refused");
        env.apply(&mut command, &["ANTHROPIC_API_KEY"]).unwrap();
        let set: Vec<_> = command.get_envs().collect();
        assert_eq!(set.len(), 1);
        assert_eq!(set[0].1, Some(OsStr::new("fake-key-0123456789")));
        // A launcher variable never passes, even when an engine would list it.
        let preload = SecretEnv::new(vec![("LD_PRELOAD".into(), SecretValue::new("x".into()))]);
        let error = preload
            .apply(&mut Command::new("engine"), &["LD_PRELOAD"])
            .unwrap_err();
        assert!(error.contains("LD_PRELOAD"));
    }

    fn vars(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    #[test]
    fn options_that_load_code_withhold_node_options_and_its_neighbours() {
        // What cmux hands its terminals, then the other ways in.
        let cmux =
            "--require=/var/folders/x/T/cmux/restore-node-options.cjs --max-old-space-size=4096";
        for options in [
            cmux,
            "--require /outside/hook.js",
            "-r /outside/hook.js",
            "--import=file:///outside/hook.mjs",
            "--loader /outside/loader.mjs",
            "--experimental-loader=/outside/loader.mjs",
            "--inspect=0.0.0.0:9229",
            "--env-file=/outside/.env",
            "--openssl-config=/outside/openssl.cnf",
            "--max-old-space-size=4096 \"--require=/outside/a b.js\"",
        ] {
            assert!(
                !passes(OsStr::new("NODE_OPTIONS"), OsStr::new(options)),
                "{options}"
            );
        }
        let names = withheld_from(vars(&[
            ("NODE_OPTIONS", cmux),
            ("NODE_PATH", "/outside/node_modules"),
            ("BUN_OPTIONS", "--preload /outside/hook.ts"),
            ("BUN_BE_BUN", "1"),
            ("LD_PRELOAD", "/outside/lib.so"),
            ("DYLD_INSERT_LIBRARIES", "/outside/lib.dylib"),
            ("PATH", "/usr/bin:/bin"),
            ("HOME", "/Users/someone"),
        ]));
        assert_eq!(
            names,
            [
                "BUN_BE_BUN",
                "BUN_OPTIONS",
                "DYLD_INSERT_LIBRARIES",
                "LD_PRELOAD",
                "NODE_OPTIONS",
                "NODE_PATH"
            ]
        );
    }

    #[test]
    fn options_that_load_nothing_pass_and_so_do_installer_variables() {
        for options in [
            "",
            "--max-old-space-size=4096",
            "--enable-source-maps --no-warnings --use-system-ca",
            "--dns-result-order=ipv4first  --unhandled-rejections=strict",
        ] {
            assert!(
                passes(OsStr::new("NODE_OPTIONS"), OsStr::new(options)),
                "{options}"
            );
        }
        // Read by the installers, not by the launchers: the engine keeps them, as it
        // keeps a CA bundle (Node only warns when it cannot read it).
        assert!(withheld_from(vars(&[
            ("BUN_INSTALL", "/Users/someone/.bun"),
            ("PNPM_HOME", "/Users/someone/Library/pnpm"),
            ("npm_config_prefix", "/Users/someone/.npm-global"),
            ("NODE_EXTRA_CA_CERTS", "/Users/someone/ca.pem"),
            ("NODE_OPTIONS", "--max-old-space-size=8192"),
        ]))
        .is_empty());
    }

    #[test]
    fn withhold_removes_from_the_command_what_this_process_has() {
        let mut command = Command::new("node");
        let names = withhold(&mut command);
        let removed: Vec<String> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(removed, names);
    }
}
