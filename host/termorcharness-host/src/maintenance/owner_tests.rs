use super::*;
use crate::maintenance::products;
use std::collections::{HashMap, HashSet};

/// An imaginary machine: files that exist, small files, links, tools and their answers.
#[derive(Default)]
struct Machine {
    files: HashSet<PathBuf>,
    scripts: HashMap<PathBuf, String>,
    links: HashMap<PathBuf, PathBuf>,
    tools: HashMap<String, PathBuf>,
    answers: HashMap<(PathBuf, String), String>,
}

impl Machine {
    fn tool(mut self, name: &str, path: &str) -> Self {
        self.tools.insert(name.into(), path.into());
        self
    }

    fn answer(mut self, program: &str, args: &str, out: &str) -> Self {
        self.answers
            .insert((program.into(), args.into()), out.into());
        self
    }

    fn file(mut self, path: &str) -> Self {
        self.files.insert(path.into());
        self
    }
}

impl Probe for Machine {
    fn exists(&self, path: &Path) -> bool {
        self.files.contains(path) || self.tools.values().any(|tool| tool == path)
    }

    fn read_small(&self, path: &Path, _max: u64) -> Option<String> {
        self.scripts.get(path).cloned()
    }

    fn real_path(&self, path: &Path) -> Option<PathBuf> {
        Some(self.links.get(path).cloned().unwrap_or_else(|| path.into()))
    }

    fn find(&self, name: &str) -> Option<PathBuf> {
        self.tools.get(name).cloned()
    }

    fn output(&self, program: &Path, args: &[&str]) -> Option<String> {
        self.answers
            .get(&(program.to_path_buf(), args.join(" ")))
            .cloned()
    }
}

fn at(resolved: &str, real: &str) -> Located {
    Located {
        resolved: resolved.into(),
        real: real.into(),
    }
}

fn of(engine: &'static str, located: &Located, machine: &Machine) -> Owner {
    of_on(engine, located, machine, Os::Unix)
}

fn of_on(engine: &'static str, located: &Located, machine: &Machine, os: Os) -> Owner {
    let ctx = Context {
        os,
        data_dir: Path::new("/Users/k/Library/Application Support/termorcharness"),
        chocolatey: None,
    };
    owner(&products::of(engine), located, &ctx, machine)
}

fn kind(owner: &Owner) -> String {
    serde_json::to_value(owner).unwrap()["kind"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn the_native_claude_is_its_installer_s() {
    let located = at(
        "/Users/k/.local/bin/claude",
        "/Users/k/.local/share/claude/versions/2.1.319",
    );
    let owner = of("claude", &located, &Machine::default());
    assert_eq!(
        serde_json::to_value(&owner).unwrap(),
        serde_json::json!({ "kind": "native", "installer": "claude", "path": "/Users/k/.local/bin/claude" })
    );
    // Found at its version, as termorcharness's own resolution may give it.
    let pinned = at(
        "/Users/k/.local/share/claude/versions/2.1.319",
        "/Users/k/.local/share/claude/versions/2.1.319",
    );
    assert_eq!(kind(&of("claude", &pinned, &Machine::default())), "native");
}

#[test]
fn the_standalone_codex_keeps_its_codex_home() {
    let located = at(
        "/Users/k/.local/bin/codex",
        "/Users/k/.codex/packages/standalone/releases/0.164.0-aarch64-apple-darwin/bin/codex",
    );
    let Owner::Native {
        installer,
        codex_home,
        executable,
        ..
    } = of("codex", &located, &Machine::default())
    else {
        panic!("Codex standalone expected");
    };
    assert_eq!(installer, "codex-standalone");
    assert_eq!(codex_home.as_deref(), Some(Path::new("/Users/k/.codex")));
    assert_eq!(executable, Path::new("/Users/k/.local/bin/codex"));
    assert_eq!(codex_home_of_root(), Some(PathBuf::from("/")));
}

fn codex_home_of_root() -> Option<PathBuf> {
    super::codex_home(Path::new("/packages/standalone/releases/x/bin/codex"))
}

/// Elsewhere than its own place, Codex's and OpenCode's updaters may act on another install.
#[test]
fn an_unproven_codex_or_opencode_is_updated_by_hand() {
    let located = at("/usr/local/bin/codex", "/usr/local/bin/codex");
    assert_eq!(
        of("codex", &located, &Machine::default()),
        Owner::Manual {
            path: "/usr/local/bin/codex".into(),
            via: None
        }
    );
    let located = at("/usr/local/bin/opencode", "/usr/local/bin/opencode");
    assert_eq!(
        kind(&of("opencode", &located, &Machine::default())),
        "manual"
    );
    // `claude update` finds its own, as T3 Code runs it.
    let located = at("/usr/local/bin/claude", "/usr/local/bin/claude");
    assert_eq!(kind(&of("claude", &located, &Machine::default())), "native");
}

#[test]
fn the_installer_of_opencode_is_recognized() {
    let located = at(
        "/Users/k/.opencode/bin/opencode",
        "/Users/k/.opencode/bin/opencode",
    );
    let owner = of("opencode", &located, &Machine::default());
    assert_eq!(
        serde_json::to_value(&owner).unwrap()["installer"],
        "opencode"
    );
}

#[test]
fn a_global_npm_package_gives_its_prefix_and_its_npm() {
    let machine = Machine::default().file("/usr/local/bin/npm");
    let located = at(
        "/usr/local/bin/claude",
        "/usr/local/lib/node_modules/@anthropic-ai/claude-code/cli.js",
    );
    assert_eq!(
        of("claude", &located, &machine),
        Owner::Npm {
            prefix: "/usr/local".into(),
            package: "@anthropic-ai/claude-code".into(),
            npm: Some("/usr/local/bin/npm".into()),
        }
    );
    // A native-looking launcher that leads to npm is npm's.
    let located = at(
        "/Users/k/.local/bin/claude",
        "/Users/k/.npm-global/lib/node_modules/@anthropic-ai/claude-code/cli.js",
    );
    let machine = Machine::default().tool("npm", "/opt/homebrew/bin/npm");
    let Owner::Npm { prefix, npm, .. } = of("claude", &located, &machine) else {
        panic!("npm expected");
    };
    assert_eq!(prefix, "/Users/k/.npm-global");
    assert_eq!(npm.as_deref(), Some(Path::new("/opt/homebrew/bin/npm")));
}

#[test]
fn the_npm_package_of_opencode_is_the_one_its_path_names() {
    let located = at(
        "/usr/local/bin/opencode",
        "/usr/local/lib/node_modules/opencode-ai/bin/opencode",
    );
    let Owner::Npm { package, .. } = of("opencode", &located, &Machine::default()) else {
        panic!("npm expected");
    };
    assert_eq!(package, "opencode-ai");
}

/// A dependency of a project, or a mise tool other than Node, is no npm global.
#[test]
fn a_nested_or_mise_package_is_not_npm_s() {
    assert_eq!(
        npm_prefix(
            Path::new("/p/node_modules/x/lib/node_modules/@openai/codex/bin/codex.js"),
            "@openai/codex"
        ),
        None
    );
    assert_eq!(
        npm_prefix(
            Path::new("/Users/k/.local/share/mise/installs/npm-openai-codex/0.1/lib/node_modules/@openai/codex/bin/codex.js"),
            "@openai/codex"
        ),
        None
    );
    assert_eq!(
        npm_prefix(
            Path::new("/Users/k/.local/share/mise/installs/node/22.1.0/lib/node_modules/@openai/codex/bin/codex.js"),
            "@openai/codex"
        )
        .as_deref(),
        Some("/Users/k/.local/share/mise/installs/node/22.1.0")
    );
    let located = at(
        "/Users/k/.local/share/mise/shims/codex",
        "/opt/homebrew/Cellar/mise/2026.1.0/bin/mise",
    );
    assert_eq!(
        of("codex", &located, &Machine::default()),
        Owner::Manual {
            path: "/opt/homebrew/Cellar/mise/2026.1.0/bin/mise".into(),
            via: Some(ManualVia::Mise)
        }
    );
}

#[test]
fn a_mise_wrapper_script_is_updated_by_hand() {
    let mut machine = Machine::default();
    machine.scripts.insert(
        "/Users/k/bin/claude".into(),
        "#!/bin/sh\nexec mise x -- claude \"$@\"\n".into(),
    );
    let located = at("/Users/k/bin/claude", "/Users/k/bin/claude");
    assert_eq!(
        of("claude", &located, &machine),
        Owner::Manual {
            path: "/Users/k/bin/claude".into(),
            via: Some(ManualVia::Mise)
        }
    );
}

#[test]
fn bun_pnpm_and_yarn_globals_are_theirs() {
    let machine = Machine::default()
        .tool("bun", "/Users/k/.bun/bin/bun")
        .tool("pnpm", "/Users/k/Library/pnpm/pnpm")
        .tool("yarn", "/usr/local/bin/yarn")
        .answer("/Users/k/Library/pnpm/pnpm", "--version", "10.12.1\n");
    let bun = at(
        "/Users/k/.bun/bin/codex",
        "/Users/k/.bun/install/global/node_modules/@openai/codex/bin/codex.js",
    );
    assert_eq!(
        of("codex", &bun, &machine),
        Owner::Bun {
            package: "@openai/codex".into(),
            bun: Some("/Users/k/.bun/bin/bun".into())
        }
    );
    let pnpm = at(
        "/Users/k/Library/pnpm/claude",
        "/Users/k/Library/pnpm/global/5/node_modules/@anthropic-ai/claude-code/cli.js",
    );
    assert_eq!(
        of("claude", &pnpm, &machine),
        Owner::Pnpm {
            package: "@anthropic-ai/claude-code".into(),
            pnpm: Some("/Users/k/Library/pnpm/pnpm".into()),
            allow_build: true,
        }
    );
    let yarn = at(
        "/usr/local/bin/opencode",
        "/Users/k/.config/yarn/global/node_modules/@opencode/cli/bin/opencode",
    );
    let Owner::Yarn { package, .. } = of("opencode", &yarn, &machine) else {
        panic!("yarn expected");
    };
    assert_eq!(package, "@opencode/cli");
    // OpenCode has two packages: a bun shim that names none is the user's to update.
    let unproven = at("/Users/k/.bun/bin/opencode", "/Users/k/.bun/bin/opencode");
    assert_eq!(kind(&of("opencode", &unproven, &machine)), "manual");
}

#[test]
fn a_homebrew_formula_needs_its_own_brew() {
    let located = at(
        "/opt/homebrew/bin/opencode",
        "/opt/homebrew/Cellar/opencode/1.19.5/bin/opencode",
    );
    let machine = Machine::default().file("/opt/homebrew/bin/brew").answer(
        "/opt/homebrew/bin/brew",
        "--prefix",
        "/opt/homebrew\n",
    );
    assert_eq!(
        of("opencode", &located, &machine),
        Owner::Homebrew {
            cask: false,
            name: "opencode".into(),
            prefix: "/opt/homebrew".into(),
            brew: "/opt/homebrew/bin/brew".into(),
        }
    );
    // A brew of another prefix, or none: nothing proves it, by hand.
    let other = Machine::default()
        .tool("brew", "/usr/local/bin/brew")
        .answer("/usr/local/bin/brew", "--prefix", "/usr/local\n");
    assert_eq!(kind(&of("opencode", &located, &other)), "manual");
    assert_eq!(
        kind(&of("opencode", &located, &Machine::default())),
        "manual"
    );
}

#[test]
fn a_homebrew_cask_is_upgraded_as_a_cask() {
    let located = at(
        "/opt/homebrew/bin/codex",
        "/opt/homebrew/Caskroom/codex/0.167.0/codex-aarch64-apple-darwin",
    );
    let machine = Machine::default()
        .tool("brew", "/opt/homebrew/bin/brew")
        .answer("/opt/homebrew/bin/brew", "--prefix", "/opt/homebrew\n");
    let Owner::Homebrew { cask, name, .. } = of("codex", &located, &machine) else {
        panic!("Homebrew expected");
    };
    assert!(cask);
    assert_eq!(name, "codex");
    assert_eq!(homebrew_keg(Path::new("/opt/homebrew/Cellar/x")), None);
}

#[test]
fn termorcharness_s_own_copy_is_never_another_s() {
    let located = at(
        "/Users/k/Library/Application Support/termorcharness/runtime/opencode/2.2.6-darwin-arm64/opencode",
        "/Users/k/Library/Application Support/termorcharness/runtime/opencode/2.2.6-darwin-arm64/opencode",
    );
    assert_eq!(
        kind(&of("opencode", &located, &Machine::default())),
        "termorcharness"
    );
}

#[test]
fn windows_npm_shims_winget_and_chocolatey() {
    let machine = Machine::default()
        .file("C:/Users/k/AppData/Roaming/npm/node_modules/@anthropic-ai/claude-code/package.json")
        .tool("npm", "C:/Program Files/nodejs/npm.cmd");
    let shim = at(
        "C:/Users/k/AppData/Roaming/npm/claude.cmd",
        "C:/Users/k/AppData/Roaming/npm/claude.cmd",
    );
    let Owner::Npm { prefix, npm, .. } = of_on("claude", &shim, &machine, Os::Windows) else {
        panic!("npm expected");
    };
    assert_eq!(prefix, "C:/Users/k/AppData/Roaming/npm");
    assert_eq!(
        npm.as_deref(),
        Some(Path::new("C:/Program Files/nodejs/npm.cmd"))
    );
    let winget = at(
        "C:\\Users\\k\\AppData\\Local\\Microsoft\\WinGet\\Links\\claude.exe",
        "C:\\Users\\k\\AppData\\Local\\Microsoft\\WinGet\\Packages\\Anthropic.ClaudeCode_x\\claude.exe",
    );
    let Owner::Manual { via, .. } = of_on("claude", &winget, &machine, Os::Windows) else {
        panic!("by hand expected");
    };
    assert_eq!(via, Some(ManualVia::Winget));
    let choco = at(
        "C:\\ProgramData\\chocolatey\\bin\\claude.exe",
        "C:\\ProgramData\\chocolatey\\bin\\claude.exe",
    );
    let Owner::Manual { via, .. } = of_on("claude", &choco, &machine, Os::Windows) else {
        panic!("by hand expected");
    };
    assert_eq!(via, Some(ManualVia::Chocolatey));
}
