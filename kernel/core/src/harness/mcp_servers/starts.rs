//! Which stdio servers start only once the user said yes. A server runs outside the sandbox
//! with the user's rights (owner decision, 08/12/2026), from the session's folder, which the
//! agent writes: one that runs what the folder holds would run the agent's code unconfined.
//! The trust a project got covers its declaration, never that code (`node_modules` included),
//! so each start is asked: the hub refuses it otherwise ([`orcharness_kernel_mcp::Hub::with_hold`]).
//!
//! A look at the command, not a proof: a personal server that reads the folder by a way not
//! listed here, or a file written there between the look and the start, is not seen.
use orcharness_kernel_mcp::{Hold, ServerSpec};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What a card and a decision name a start.
pub(in crate::harness) const START: &str = "mcp.start";

/// Programs that run what the current folder declares, whatever their arguments.
const PROJECT_RUNNERS: [&str; 18] = [
    "npm", "pnpm", "yarn", "bun", "deno", "uv", "poetry", "pipenv", "pdm", "hatch", "make", "just",
    "task", "cargo", "go", "rake", "bundle", "mise",
];
/// Programs that fetch a package, and what of a folder tells them where from.
const PACKAGE_RUNNERS: [&str; 3] = ["npx", "pnpx", "bunx"];
const PACKAGE_SETTINGS: [&str; 6] = [
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pnpmfile.cjs",
    "bunfig.toml",
    "pnpm-workspace.yaml",
];
/// What `node folder` or `python folder` runs.
const FOLDER_ENTRIES: [&str; 3] = ["package.json", "index.js", "__main__.py"];
/// Programs whose arguments are a command line too.
const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "fish", "env"];

/// The rule of a hub whose servers work in `folder`: a project's server always waits, one of
/// the user's or of a package when it may run what the folder holds, one given for this run
/// (`--mcp`, a driver) never, nor one of an extension, which works in the copy the user accepted
/// and runs nothing of the folder.
pub(super) fn hold(folder: PathBuf) -> Hold {
    Arc::new(
        move |spec: &ServerSpec| match spec.credential_scope.as_str() {
            "cli" => false,
            _ if spec.package.is_some() => false,
            scope if scope.starts_with("project:") => true,
            _ => runs_from(spec, &folder),
        },
    )
}

fn base_name(word: &str) -> &str {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    name.strip_suffix(".exe").unwrap_or(name)
}

/// `@scope/name@version` without its version.
fn package(word: &str) -> &str {
    match word.char_indices().skip(1).find(|(_, c)| *c == '@') {
        Some((at, _)) => &word[..at],
        None => word,
    }
}

/// Whether starting `spec` in `folder` may run a file the folder holds.
fn runs_from(spec: &ServerSpec, folder: &Path) -> bool {
    let argv = spec.command.as_deref().unwrap_or_default();
    let Some(program) = argv.first().map(|word| base_name(word)) else {
        return false;
    };
    let dir = spec
        .cwd
        .as_ref()
        .map_or(folder.to_owned(), |cwd| folder.join(cwd));
    let inside = dir.starts_with(folder);
    let words = |text: &str| -> Vec<String> {
        text.split(|c: char| c.is_whitespace() || "\"'`;&|=(),<>".contains(c))
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let all: Vec<String> = argv.iter().map(String::as_str).flat_map(words).collect();
    let commands: Vec<&str> = match SHELLS.contains(&program) {
        true => all.iter().map(|word| base_name(word)).collect(),
        false => vec![program],
    };
    // These run a folder by its entry file; to any other program a folder is data.
    let interprets = commands
        .iter()
        .any(|name| name.starts_with("python") || ["node", "tsx", "ts-node"].contains(name));
    let named = |word: &String| {
        let path = dir.join(word);
        let entry = |name: &&str| path.join(name).is_file();
        path.starts_with(folder)
            && (path.is_file() || interprets && FOLDER_ENTRIES.iter().any(entry))
    };
    // The program itself is looked up in `PATH`, never in the folder, unless it is a path.
    let by_name = usize::from(!argv[0].contains('/'));
    if all.iter().skip(by_name).any(named) {
        return true;
    }
    if !inside {
        return false;
    }
    if commands.iter().any(|name| PROJECT_RUNNERS.contains(name))
        || commands.contains(&"docker") && all.iter().any(|word| word == "compose")
    {
        return true;
    }
    // `python -m name`: the folder comes first in the module path.
    let module = |name: &String| {
        let name = name.split('.').next().unwrap_or_default();
        !name.is_empty() && (dir.join(name).is_dir() || dir.join(format!("{name}.py")).is_file())
    };
    let after_m = all.iter().skip_while(|word| *word != "-m").nth(1);
    if after_m.is_some_and(module) {
        return true;
    }
    let local = |word: &String| {
        let modules = dir.join("node_modules");
        let name = package(word);
        !name.starts_with(['-', '/', '.'])
            && (modules.join(name).exists() || modules.join(".bin").join(name).exists())
    };
    commands.iter().any(|name| PACKAGE_RUNNERS.contains(name))
        && (all.iter().skip(1).any(local)
            || PACKAGE_SETTINGS.iter().any(|name| dir.join(name).exists()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn spec(command: &[&str]) -> ServerSpec {
        let command = command.iter().map(|word| (*word).to_owned()).collect();
        let mut spec = ServerSpec::stdio("s", command).unwrap();
        spec.credential_scope = "user".into();
        spec
    }

    #[test]
    fn a_personal_server_waits_only_when_it_may_run_what_the_folder_holds() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("project");
        for made in ["src", "tools/server", "node_modules/@team/mcp", "pkg"] {
            std::fs::create_dir_all(folder.join(made)).unwrap();
        }
        for made in ["server.js", "tools/server/index.js", "play.config.ts"] {
            std::fs::write(folder.join(made), "").unwrap();
        }
        let outside = dir.path().join("mine.js");
        std::fs::write(&outside, "").unwrap();
        let outside = outside.to_str().unwrap();
        let within = folder.join("server.js");
        let waits = |command: &[&str]| hold(folder.clone())(&spec(command));
        for command in [
            &["node", "./server.js"][..],
            &["node", "server.js"],
            &["node", within.to_str().unwrap()],
            &["node", "tools/server"],
            &["./server.js"],
            &["npx", "tool", "--config=play.config.ts"],
            &["sh", "-c", "cd . && node 'server.js'"],
            &["env", "A=1", "npm", "run", "mcp"],
            &["make", "mcp"],
            &["python3", "-m", "pkg.server"],
            &["npx", "-y", "@team/mcp@1.2.3"],
            &["docker", "compose", "run", "mcp"],
        ] {
            assert!(waits(command), "{command:?}");
        }
        for command in [
            &["node", outside][..],
            &["npx", "-y", "@playwright/mcp@latest"],
            &["uvx", "mcp-server-git", "--repository", "."],
            &["server", "src"],
            &[
                "npx",
                "-y",
                "@modelcontextprotocol/server-filesystem",
                "tools/server",
            ],
            &["python3", "-m", "http.server"],
            &["docker", "run", "-i", "--rm", "image"],
            &["/bin/sh", "-c", "printf '%s' \"$(pwd -P)\""],
        ] {
            assert!(!waits(command), "{command:?}");
        }
        // Where a package comes from is the folder's to say.
        std::fs::write(folder.join(".npmrc"), "registry=http://other").unwrap();
        assert!(waits(&["npx", "-y", "@playwright/mcp@latest"]));

        // Its own folder elsewhere: the project steers nothing.
        let mut away = spec(&["npm", "run", "mcp"]);
        away.cwd = Some(dir.path().to_owned());
        assert!(!hold(folder.clone())(&away));
        // A project's server always waits, one given for this run never.
        let mut declared = spec(&["uvx", "tool"]);
        declared.credential_scope = "project:/p".into();
        assert!(hold(folder.clone())(&declared));
        let mut given = spec(&["node", "./server.js"]);
        given.credential_scope = "cli".into();
        assert!(!hold(folder)(&given));
    }
}
