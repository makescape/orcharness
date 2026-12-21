//! The command that updates a program, from who installed it. `command` is only shown,
//! quoted as a terminal would read it: the program's name (`codex update`), never the
//! path of the binary. Orcharness runs `executable` with `args`, never through a shell. A
//! tool that runs only through one (an npm `.cmd` shim on Windows) leaves the command
//! to the user.
use super::owner::{ManualVia, Os, Owner};
use super::products::NativeInstaller;
use std::path::{Path, PathBuf};

/// One update to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateAction {
    /// What a terminal would run, for the window: never executed.
    pub command: String,
    /// Program that owns the update operation.
    pub executable: PathBuf,
    /// Arguments supplied directly to the updater executable.
    pub args: Vec<String>,
    /// Two updates with the same key never run at once (one Homebrew, one npm prefix).
    pub lock_key: String,
    /// Added to the user's environment.
    pub env: Vec<(String, String)>,
}

/// A word as a POSIX shell, or PowerShell on Windows, reads it.
fn quote(word: &str, os: Os) -> String {
    let safe = |c: char| {
        c.is_ascii_alphanumeric() || "_./:@=-".contains(c) || (os == Os::Windows && c == '\\')
    };
    if !word.is_empty() && word.chars().all(safe) {
        return word.to_owned();
    }
    match os {
        Os::Unix => format!("'{}'", word.replace('\'', "'\\''")),
        Os::Windows => format!(
            "'{}'",
            word.replace('\'', "''")
                .replace('\u{2018}', "\u{2018}\u{2018}")
                .replace('\u{2019}', "\u{2019}\u{2019}")
        ),
    }
}

fn command_line(shown: &str, args: &[String], os: Os) -> String {
    let executable = quote(shown, os);
    // In PowerShell, a quoted program runs only after `&`.
    let executable = match os == Os::Windows && executable != shown {
        true => format!("& {executable}"),
        false => executable,
    };
    std::iter::once(executable)
        .chain(args.iter().map(|arg| quote(arg, os)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A script a shell must run: not orcharness's to start.
fn runs_through_a_shell(tool: &Path) -> bool {
    tool.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "cmd" | "bat" | "ps1"))
}

/// What updates an install, runnable or not.
struct Planned {
    /// The program's name in `command`.
    shown: String,
    executable: Option<PathBuf>,
    args: Vec<String>,
    lock_key: String,
    env: Vec<(String, String)>,
}

fn plan(
    shown: String,
    executable: Option<PathBuf>,
    args: Vec<String>,
    lock_key: String,
    env: Vec<(String, String)>,
) -> Planned {
    Planned {
        shown,
        executable,
        args,
        lock_key,
        env,
    }
}

/// The installer of `owner` can be asked for one version (DEV-ESC-99): a package manager
/// (`<package>@<version>`) or OpenCode's own (`opencode upgrade <version>`). Not
/// `codex update`, `claude update`, nor `brew upgrade`, which only go to the latest.
pub fn pins(owner: &Owner) -> bool {
    match owner {
        Owner::Npm { .. } | Owner::Bun { .. } | Owner::Pnpm { .. } | Owner::Yarn { .. } => true,
        Owner::Native { native, .. } => *native == NativeInstaller::OpenCode,
        _ => false,
    }
}

/// What updates the install of `owner`, to `version` when its installer [`pins`] one, else
/// to the latest; `None` for an owner that has no command.
fn planned(owner: &Owner, version: Option<&str>) -> Option<Planned> {
    let strings = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
    let version = version.filter(|_| pins(owner));
    let spec = |package: &str| format!("{package}@{}", version.unwrap_or("latest"));
    Some(match owner {
        Owner::Native {
            native,
            executable,
            codex_home,
            ..
        } => {
            let env = match (native, codex_home) {
                (NativeInstaller::CodexStandalone, Some(home)) => {
                    vec![("CODEX_HOME".to_owned(), home.display().to_string())]
                }
                _ => Vec::new(),
            };
            let mut args = strings(native.args());
            // `opencode upgrade [target]`, « with or without a leading v ».
            args.extend(version.map(str::to_owned));
            plan(
                native.program().to_owned(),
                Some(executable.clone()),
                args,
                format!("{}-native", native.name()),
                env,
            )
        }
        Owner::Npm {
            prefix,
            package,
            npm,
        } => plan(
            "npm".into(),
            npm.clone(),
            // npm 12 runs a native package's scripts only when allowed; older npm warns.
            vec![
                "install".into(),
                "-g".into(),
                "--prefix".into(),
                prefix.clone(),
                format!("--allow-scripts={package}"),
                spec(package),
            ],
            format!(
                "npm-global:{}",
                prefix.replace('\\', "/").to_ascii_lowercase()
            ),
            Vec::new(),
        ),
        Owner::Bun { package, bun } => plan(
            "bun".into(),
            bun.clone(),
            vec!["i".into(), "-g".into(), spec(package)],
            "bun-global".into(),
            Vec::new(),
        ),
        Owner::Pnpm {
            package,
            pnpm,
            allow_build,
        } => {
            let mut args = vec!["add".to_owned(), "-g".to_owned()];
            if *allow_build {
                args.push(format!("--allow-build={package}"));
            }
            args.push(spec(package));
            plan(
                "pnpm".into(),
                pnpm.clone(),
                args,
                "pnpm-global".into(),
                Vec::new(),
            )
        }
        Owner::Yarn { package, yarn } => plan(
            "yarn".into(),
            yarn.clone(),
            vec!["global".into(), "add".into(), spec(package)],
            "yarn-global".into(),
            Vec::new(),
        ),
        Owner::Homebrew {
            cask, name, brew, ..
        } => {
            let mut args = vec!["upgrade".to_owned()];
            if *cask {
                args.push("--cask".into());
            }
            args.push(name.clone());
            plan(
                "brew".into(),
                Some(brew.clone()),
                args,
                "homebrew".into(),
                Vec::new(),
            )
        }
        Owner::Orcharness { .. } | Owner::Manual { .. } | Owner::Missing => return None,
    })
}

/// The update orcharness runs for `owner`, to `version` when its installer [`pins`] one:
/// `None` for its own copy, an install nothing proves, or a tool that is missing or runs
/// only through a shell.
pub fn update_action(owner: &Owner, os: Os, version: Option<&str>) -> Option<UpdateAction> {
    let planned = planned(owner, version)?;
    let executable = planned
        .executable
        .filter(|tool| !runs_through_a_shell(tool))?;
    Some(UpdateAction {
        command: command_line(&planned.shown, &planned.args, os),
        executable,
        args: planned.args,
        lock_key: planned.lock_key,
        env: planned.env,
    })
}

/// The command the user runs by hand when orcharness cannot: the planned one when its tool
/// is missing or runs through a shell, Chocolatey's own. Never executed.
pub fn manual_command(owner: &Owner, os: Os, version: Option<&str>) -> Option<String> {
    if update_action(owner, os, version).is_some() {
        return None;
    }
    if let Owner::Manual {
        via: Some(ManualVia::Chocolatey),
        ..
    } = owner
    {
        return Some("choco upgrade claude-code".into());
    }
    let planned = planned(owner, version)?;
    Some(command_line(&planned.shown, &planned.args, os))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn native_claude() -> Owner {
        Owner::Native {
            installer: "claude",
            path: "/Users/k/.local/bin/claude".into(),
            native: NativeInstaller::Claude,
            executable: "/Users/k/.local/bin/claude".into(),
            codex_home: None,
        }
    }

    #[test]
    fn a_native_install_updates_itself() {
        let action = update_action(&native_claude(), Os::Unix, None).unwrap();
        assert_eq!(action.command, "claude update");
        assert_eq!(action.executable, Path::new("/Users/k/.local/bin/claude"));
        assert_eq!(action.args, ["update"]);
        assert_eq!(action.lock_key, "claude-native");
        let codex = Owner::Native {
            installer: "codex-standalone",
            path: "/Users/k/.codex/packages/standalone/releases/0.164.0-aarch64-apple-darwin/bin/codex".into(),
            native: NativeInstaller::CodexStandalone,
            executable: "/Users/k/.codex/packages/standalone/releases/0.164.0-aarch64-apple-darwin/bin/codex".into(),
            codex_home: Some("/Users/k/.codex".into()),
        };
        let action = update_action(&codex, Os::Unix, None).unwrap();
        assert_eq!(action.command, "codex update");
        assert_eq!(
            action.executable,
            Path::new(
                "/Users/k/.codex/packages/standalone/releases/0.164.0-aarch64-apple-darwin/bin/codex"
            )
        );
        assert_eq!(
            action.env,
            [("CODEX_HOME".to_owned(), "/Users/k/.codex".to_owned())]
        );
        assert_eq!(
            update_action(&codex, Os::Windows, None).unwrap().command,
            "codex update"
        );
    }

    #[test]
    fn package_managers_install_the_latest_package() {
        let npm = Owner::Npm {
            prefix: "/Users/k/.npm-global".into(),
            package: "@openai/codex".into(),
            npm: Some("/opt/homebrew/bin/npm".into()),
        };
        let action = update_action(&npm, Os::Unix, None).unwrap();
        assert_eq!(
            action.command,
            "npm install -g --prefix /Users/k/.npm-global --allow-scripts=@openai/codex @openai/codex@latest"
        );
        assert_eq!(action.executable, Path::new("/opt/homebrew/bin/npm"));
        assert_eq!(action.lock_key, "npm-global:/users/k/.npm-global");
        let pnpm = Owner::Pnpm {
            package: "@anthropic-ai/claude-code".into(),
            pnpm: Some("/p/pnpm".into()),
            allow_build: true,
        };
        assert_eq!(
            update_action(&pnpm, Os::Unix, None).unwrap().command,
            "pnpm add -g --allow-build=@anthropic-ai/claude-code @anthropic-ai/claude-code@latest"
        );
        let brew = Owner::Homebrew {
            cask: true,
            name: "claude-code".into(),
            prefix: "/opt/homebrew".into(),
            brew: "/opt/homebrew/bin/brew".into(),
        };
        let action = update_action(&brew, Os::Unix, None).unwrap();
        assert_eq!(action.command, "brew upgrade --cask claude-code");
        assert_eq!(action.executable, Path::new("/opt/homebrew/bin/brew"));
        assert_eq!(action.lock_key, "homebrew");
    }

    /// No command runs through a shell: a missing tool or a `.cmd` leaves it to the user.
    #[test]
    fn a_command_orcharness_kernel_cannot_run_is_shown_to_the_user() {
        let windows = Owner::Npm {
            prefix: "C:/Users/k/AppData/Roaming/npm".into(),
            package: "@anthropic-ai/claude-code".into(),
            npm: Some("C:/Program Files/nodejs/npm.cmd".into()),
        };
        assert_eq!(update_action(&windows, Os::Windows, None), None);
        assert_eq!(
            manual_command(&windows, Os::Windows, None).as_deref(),
            Some("npm install -g --prefix C:/Users/k/AppData/Roaming/npm --allow-scripts=@anthropic-ai/claude-code @anthropic-ai/claude-code@latest")
        );
        let missing = Owner::Bun {
            package: "@openai/codex".into(),
            bun: None,
        };
        assert_eq!(update_action(&missing, Os::Unix, None), None);
        assert_eq!(
            manual_command(&missing, Os::Unix, None).as_deref(),
            Some("bun i -g @openai/codex@latest")
        );
        assert_eq!(manual_command(&native_claude(), Os::Unix, None), None);
    }

    #[test]
    fn orcharness_kernel_s_copy_and_unknown_installs_have_no_command() {
        for owner in [
            Owner::Orcharness {
                path: "/d/runtime/codex".into(),
            },
            Owner::Manual {
                path: "/x".into(),
                via: None,
            },
            Owner::Manual {
                path: "/x".into(),
                via: Some(ManualVia::Mise),
            },
            Owner::Missing,
        ] {
            assert_eq!(update_action(&owner, Os::Unix, None), None);
            assert_eq!(manual_command(&owner, Os::Unix, None), None);
        }
        let choco = Owner::Manual {
            path: "C:/ProgramData/chocolatey/bin/claude.exe".into(),
            via: Some(ManualVia::Chocolatey),
        };
        assert_eq!(
            manual_command(&choco, Os::Windows, None).as_deref(),
            Some("choco upgrade claude-code")
        );
    }

    /// DEV-ESC-99: a package manager and OpenCode's installer go to the version asked;
    /// `codex update` and `brew upgrade` know only the latest.
    #[test]
    fn an_installer_that_pins_goes_to_the_version_asked() {
        let bun = Owner::Bun {
            package: "@openai/codex".into(),
            bun: Some("/b/bun".into()),
        };
        assert!(pins(&bun));
        assert_eq!(
            update_action(&bun, Os::Unix, Some("0.164.0")).unwrap().args,
            ["i", "-g", "@openai/codex@0.164.0"]
        );
        let npm = Owner::Npm {
            prefix: "/p".into(),
            package: "@openai/codex".into(),
            npm: Some("/p/bin/npm".into()),
        };
        assert!(update_action(&npm, Os::Unix, Some("0.164.0"))
            .unwrap()
            .command
            .ends_with(" @openai/codex@0.164.0"));
        let yarn = Owner::Yarn {
            package: "opencode-ai".into(),
            yarn: None,
        };
        assert_eq!(
            manual_command(&yarn, Os::Unix, Some("2.2.6")).as_deref(),
            Some("yarn global add opencode-ai@2.2.6")
        );
        let opencode = Owner::Native {
            installer: "opencode",
            path: "/h/.opencode/bin/opencode".into(),
            native: NativeInstaller::OpenCode,
            executable: "/h/.opencode/bin/opencode".into(),
            codex_home: None,
        };
        assert_eq!(
            update_action(&opencode, Os::Unix, Some("2.2.6"))
                .unwrap()
                .args,
            ["upgrade", "--method", "curl", "2.2.6"]
        );
        let standalone = Owner::Native {
            installer: "codex-standalone",
            path: "/h/.codex/packages/standalone/codex".into(),
            native: NativeInstaller::CodexStandalone,
            executable: "/h/.codex/packages/standalone/codex".into(),
            codex_home: None,
        };
        let brew = Owner::Homebrew {
            cask: false,
            name: "codex".into(),
            prefix: "/opt/homebrew".into(),
            brew: "/opt/homebrew/bin/brew".into(),
        };
        for owner in [standalone, brew, native_claude()] {
            assert!(!pins(&owner));
            // Asked for a version, it runs what it can: the latest, never a made-up flag.
            assert_eq!(
                update_action(&owner, Os::Unix, Some("1.0.0")),
                update_action(&owner, Os::Unix, None)
            );
        }
    }

    #[test]
    fn a_word_is_quoted_only_when_needed() {
        assert_eq!(
            quote("@openai/codex@latest", Os::Unix),
            "@openai/codex@latest"
        );
        assert_eq!(quote("it's", Os::Unix), "'it'\\''s'");
        assert_eq!(
            quote("C:\\Program Files\\x", Os::Windows),
            "'C:\\Program Files\\x'"
        );
        assert_eq!(quote("", Os::Unix), "''");
        assert_eq!(
            command_line("/Users/k/My Tools/codex", &["update".into()], Os::Unix),
            "'/Users/k/My Tools/codex' update"
        );
        assert_eq!(
            command_line("/Users/k/My Tools/codex", &["update".into()], Os::Windows),
            "& '/Users/k/My Tools/codex' update"
        );
    }
}
