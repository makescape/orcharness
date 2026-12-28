//! Who installed the program of an engine, read from where it is and where its links
//! lead, as T3 Code does (`maintenanceResolver.ts`): the proof is in the path, and a
//! path that proves nothing is the user's to update by hand.
use super::probe::Probe;
use super::products::{NativeInstaller, Product};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Largest script read to tell a mise wrapper (`mise x -- claude`).
const MISE_WRAPPER_MAX_BYTES: u64 = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Platform family used to interpret installer paths and shims.
pub enum Os {
    /// Unix directory layout and executable conventions.
    Unix,
    /// Windows directory layout and package-manager shims.
    Windows,
}

impl Os {
    /// Returns the platform family of this process.
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Unix
        }
    }
}

/// The program as found (`resolved`, along the PATH) and the file its links lead to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    /// Path found on the program search path.
    pub resolved: PathBuf,
    /// Filesystem path after following links.
    pub real: PathBuf,
}

/// What the detection knows of the machine beside the program.
pub(crate) struct Context<'a> {
    pub os: Os,
    /// orcharness's data directory: what is under its `runtime/` is orcharness's copy.
    pub data_dir: &'a Path,
    /// `ChocolateyInstall`, where Chocolatey keeps its shims.
    pub chocolatey: Option<&'a str>,
}

pub use orcharness_rpc::programs::ManualVia;

/// Who installed the program of an engine on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Owner {
    /// The engine's own installer, which updates in place.
    #[serde(rename_all = "camelCase")]
    Native {
        /// Stable name for the recognized native installer.
        installer: &'static str,
        /// Display path of the executable it owns.
        path: String,
        #[serde(skip)]
        /// Installer selected for the update action.
        native: NativeInstaller,
        #[serde(skip)]
        /// Executable to invoke for an in-place update.
        executable: PathBuf,
        /// Codex standalone: the `CODEX_HOME` its updater reads.
        #[serde(skip)]
        codex_home: Option<PathBuf>,
    },
    /// A global npm package, under `prefix`.
    #[serde(rename_all = "camelCase")]
    Npm {
        /// Prefix in which the package manager installed this global package.
        prefix: String,
        /// Name of the installed package.
        package: String,
        #[serde(skip)]
        /// Discovered npm executable, if available for updates.
        npm: Option<PathBuf>,
    },
    #[serde(rename_all = "camelCase")]
    /// A global package installed by Bun.
    Bun {
        /// Name of the installed package.
        package: String,
        #[serde(skip)]
        /// Discovered Bun executable, if available for updates.
        bun: Option<PathBuf>,
    },
    #[serde(rename_all = "camelCase")]
    /// A global package installed by pnpm.
    Pnpm {
        /// Name of the installed package.
        package: String,
        #[serde(skip)]
        /// Discovered pnpm executable, if available for updates.
        pnpm: Option<PathBuf>,
        /// pnpm 10.4 and later skip the package's scripts unless allowed by name.
        #[serde(skip)]
        allow_build: bool,
    },
    #[serde(rename_all = "camelCase")]
    /// A global package installed by Yarn.
    Yarn {
        /// Name of the installed package.
        package: String,
        #[serde(skip)]
        /// Discovered Yarn executable, if available for updates.
        yarn: Option<PathBuf>,
    },
    /// A formula (`Cellar/<name>/`) or a cask (`Caskroom/<name>/`) of the Homebrew at
    /// `prefix`, which `brew --prefix` confirmed.
    #[serde(rename_all = "camelCase")]
    Homebrew {
        /// Whether this installation is a cask rather than a formula.
        cask: bool,
        /// Name of the installed formula or cask.
        name: String,
        /// Homebrew prefix that contains the installation.
        prefix: String,
        #[serde(skip)]
        /// Executable belonging to that Homebrew prefix.
        brew: PathBuf,
    },
    /// orcharness's own copy (`runtime/` of its data): its version follows orcharness's.
    #[serde(rename_all = "camelCase")]
    Orcharness {
        /// Display path of the managed program.
        path: String,
    },
    /// Nothing proves who installed it: the user updates it with the tool they used.
    #[serde(rename_all = "camelCase")]
    Manual {
        /// Display path of the program the user maintains.
        path: String,
        /// Installer hint when the path identifies a tool but offers no managed update.
        via: Option<ManualVia>,
    },
    /// No program of this engine on the machine.
    Missing,
}

fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Matched lowercased; ASCII lowercasing keeps the byte offsets of the original.
fn lower(path: &Path) -> String {
    slashes(path).to_ascii_lowercase()
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

/// The tool a mise layout installs, from what precedes `lib/node_modules/`.
fn mise_tool(before: &str) -> Option<&str> {
    let at = before.rfind("/mise/installs/")?;
    let mut rest = before[at + "/mise/installs/".len()..].split('/');
    let (tool, _version) = (rest.next()?, rest.next()?);
    rest.next().is_none().then_some(tool)
}

/// `<prefix>/lib/node_modules/<package>/…`: the npm prefix of a global install, unless
/// the package sits inside another (a project's dependency) or in a mise tool other
/// than Node.
pub(crate) fn npm_prefix(real: &Path, package: &str) -> Option<String> {
    let original = slashes(real);
    let lowered = original.to_ascii_lowercase();
    let segment = format!("/lib/node_modules/{}/", package.to_ascii_lowercase());
    let at = lowered.rfind(&segment)?;
    if lowered[..at].contains("/node_modules/") {
        return None;
    }
    if mise_tool(&lowered[..at]).is_some_and(|tool| tool != "node") {
        return None;
    }
    Some(if at == 0 {
        "/".into()
    } else {
        original[..at].to_owned()
    })
}

/// `<CODEX_HOME>/packages/standalone/…`.
pub(crate) fn codex_home(path: &Path) -> Option<PathBuf> {
    let original = slashes(path);
    let at = original
        .to_ascii_lowercase()
        .find("/packages/standalone/")?;
    let home = &original[..at];
    // Keep the root's separator: `C:` alone is relative to a drive's current folder.
    let root = home.is_empty() || (home.len() == 2 && home.ends_with(':'));
    let end = if root { at + 1 } else { at };
    Some(PathBuf::from(&path.to_string_lossy()[..end]))
}

fn is_native(installer: NativeInstaller, lowered: &str) -> bool {
    match installer {
        NativeInstaller::Claude => {
            lowered.ends_with("/.local/bin/claude")
                || lowered.ends_with("/.local/bin/claude.exe")
                || lowered.contains("/.local/share/claude/")
        }
        NativeInstaller::CodexStandalone => lowered.contains("/packages/standalone/"),
        NativeInstaller::Grok => ["/.grok/downloads/", "/.grok/bin/"]
            .iter()
            .any(|place| lowered.contains(place)),
        NativeInstaller::OpenCode => {
            lowered.ends_with("/.opencode/bin/opencode")
                || lowered.ends_with("/.opencode/bin/opencode.exe")
        }
    }
}

fn is_mise_path(lowered: &str) -> bool {
    ["/mise/installs/", "/mise/shims/", "/mise/command-wrappers/"]
        .iter()
        .any(|marker| lowered.contains(marker))
        || lowered.ends_with("/mise")
        || lowered.ends_with("/mise.exe")
}

fn is_mise_wrapper(probe: &dyn Probe, real: &Path) -> bool {
    let Some(script) = probe.read_small(real, MISE_WRAPPER_MAX_BYTES) else {
        return false;
    };
    let words: Vec<&str> = script.split_whitespace().collect();
    script.starts_with("#!")
        && words
            .windows(2)
            .any(|pair| pair[0] == "mise" && matches!(pair[1], "x" | "exec"))
}

fn is_pnpm_global(lowered: &str) -> bool {
    [
        "/.local/share/pnpm/",
        "/library/pnpm/",
        "/local/share/pnpm/",
        "/appdata/local/pnpm/",
        "/pnpm/global/",
    ]
    .iter()
    .any(|marker| lowered.contains(marker))
}

fn is_yarn_global(lowered: &str) -> bool {
    lowered.contains("/yarn/global/node_modules/")
        || lowered.contains("/yarn/data/global/node_modules/")
}

fn is_winget_claude(lowered: &str) -> bool {
    lowered.ends_with("/winget/links/claude.exe")
        || (lowered.contains("/winget/packages/anthropic.claudecode_")
            && lowered.ends_with("/claude.exe"))
}

fn is_chocolatey_claude(lowered: &str, root: Option<&str>) -> bool {
    let ends = |prefix: &str| {
        lowered == format!("{prefix}/bin/claude.exe")
            || lowered == format!("{prefix}/lib/claude-code/tools/claude.exe")
    };
    lowered.ends_with("/chocolatey/bin/claude.exe")
        || lowered.ends_with("/chocolatey/lib/claude-code/tools/claude.exe")
        || root.is_some_and(|root| {
            ends(
                &root
                    .replace('\\', "/")
                    .trim_end_matches('/')
                    .to_ascii_lowercase(),
            )
        })
}

/// `<prefix>/Cellar/<name>/<version>/…` or `<prefix>/Caskroom/<name>/<version>/…`.
pub(crate) fn homebrew_keg(real: &Path) -> Option<(bool, String, String)> {
    let original = slashes(real);
    let lowered = original.to_ascii_lowercase();
    let (at, cask, marker) = [("/cellar/", false), ("/caskroom/", true)]
        .iter()
        .filter_map(|(marker, cask)| lowered.rfind(marker).map(|at| (at, *cask, *marker)))
        .max_by_key(|(at, ..)| *at)?;
    let mut rest = original[at + marker.len()..].splitn(3, '/');
    let (name, version, after) = (rest.next()?, rest.next()?, rest.next()?);
    (!name.is_empty() && !version.is_empty() && !after.is_empty())
        .then(|| (cask, name.to_owned(), original[..at].to_owned()))
}

/// The package a global install is, when its path says it; else the product's only one.
fn proven_package(product: &Product, lowered: &[String]) -> Option<String> {
    let proven = product.packages.iter().find(|package| {
        let segment = format!("/node_modules/{}/", package.to_ascii_lowercase());
        lowered.iter().any(|path| path.contains(&segment))
    });
    match (proven, product.packages) {
        (Some(package), _) => Some((*package).to_owned()),
        (None, [only]) => Some((*only).to_owned()),
        _ => None,
    }
}

/// The Homebrew of `prefix`, once its own `brew --prefix` says it is that one: a GUI
/// app may lack Homebrew on its PATH, so the keg's `brew` comes first.
fn verified_homebrew(probe: &dyn Probe, cask: bool, name: String, prefix: String) -> Option<Owner> {
    let keg_brew = Path::new(&prefix).join("bin/brew");
    let brew = match probe.exists(&keg_brew) {
        true => keg_brew,
        false => probe.find("brew")?,
    };
    let answered = probe.output(&brew, &["--prefix"])?;
    let answered = PathBuf::from(answered.trim());
    let real = probe.real_path(&answered).unwrap_or(answered);
    (lower(&real) == lower(Path::new(&prefix))).then_some(Owner::Homebrew {
        cask,
        name,
        prefix,
        brew,
    })
}

fn native(installer: NativeInstaller, at: &Located) -> Owner {
    let codex_home = (installer == NativeInstaller::CodexStandalone)
        .then(|| codex_home(&at.real).or_else(|| codex_home(&at.resolved)))
        .flatten();
    Owner::Native {
        installer: installer.name(),
        path: shown(&at.resolved),
        native: installer,
        executable: at.resolved.clone(),
        codex_home,
    }
}

/// Who installed the program `at` of `product`.
pub(crate) fn owner(
    product: &Product,
    at: &Located,
    ctx: &Context<'_>,
    probe: &dyn Probe,
) -> Owner {
    let paths = [lower(&at.resolved), lower(&at.real)];
    let manual = |via| Owner::Manual {
        path: shown(&at.real),
        via,
    };
    let runtime = format!("{}/", lower(&ctx.data_dir.join("runtime")));
    let runtime_real = probe
        .real_path(ctx.data_dir)
        .map(|dir| format!("{}/", lower(&dir.join("runtime"))));
    if paths.iter().any(|path| {
        path.starts_with(&runtime) || runtime_real.as_ref().is_some_and(|r| path.starts_with(r))
    }) {
        return Owner::Orcharness {
            path: shown(&at.resolved),
        };
    }
    let claude = product.native == Some(NativeInstaller::Claude);
    if claude && ctx.os == Os::Windows {
        if paths.iter().any(|path| is_winget_claude(path)) {
            return manual(Some(ManualVia::Winget));
        }
        if paths
            .iter()
            .any(|path| is_chocolatey_claude(path, ctx.chocolatey))
        {
            return manual(Some(ManualVia::Chocolatey));
        }
    }
    let npm_owned = |package: &&str| npm_prefix(&at.real, package).is_some();
    let mise = paths.iter().any(|path| is_mise_path(path)) || is_mise_wrapper(probe, &at.real);
    // A native-looking launcher can still lead to an npm or mise install.
    if let Some(installer) = product.native {
        if paths.iter().any(|path| is_native(installer, path))
            && !product.packages.iter().any(npm_owned)
            && !mise
        {
            return native(installer, at);
        }
    }
    // Under another `node_modules`, the engine's own updater could act on the wrong install.
    let fallback = match product.native {
        Some(installer)
            if !installer.requires_its_path()
                && !paths.iter().any(|path| path.contains("/node_modules/")) =>
        {
            native(installer, at)
        }
        _ => manual(None),
    };
    let package = || proven_package(product, &paths);
    if paths.iter().any(|path| path.contains("/.bun/bin/")) {
        return package().map_or(fallback.clone(), |package| Owner::Bun {
            package,
            bun: probe.find("bun"),
        });
    }
    if paths.iter().any(|path| is_pnpm_global(path)) {
        return package().map_or(fallback.clone(), |package| {
            let pnpm = probe.find("pnpm");
            let allow_build = pnpm
                .as_ref()
                .and_then(|pnpm| probe.output(pnpm, &["--version"]))
                .and_then(|version| super::latest::semver(&version))
                .is_some_and(|version| version >= (10, 4, 0));
            Owner::Pnpm {
                package,
                pnpm,
                allow_build,
            }
        });
    }
    if paths.iter().any(|path| is_yarn_global(path)) {
        return package().map_or(fallback.clone(), |package| Owner::Yarn {
            package,
            yarn: probe.find("yarn"),
        });
    }
    // npm's proof outranks a Homebrew keg around it: Homebrew Node's globals are npm's.
    for package in product.packages {
        let prefix = npm_prefix(&at.real, package).or_else(|| {
            // Windows: npm's shims sit beside `node_modules`.
            let shims = at.resolved.parent()?;
            let manifest = shims
                .join("node_modules")
                .join(package)
                .join("package.json");
            (ctx.os == Os::Windows && probe.exists(&manifest)).then(|| shown(shims))
        });
        if let Some(prefix) = prefix {
            let own = Path::new(&prefix).join("bin/npm");
            let npm = match ctx.os == Os::Unix && probe.exists(&own) {
                true => Some(own),
                false => probe.find("npm"),
            };
            return Owner::Npm {
                prefix,
                package: (*package).to_owned(),
                npm,
            };
        }
    }
    let keg = homebrew_keg(&at.real);
    // Mise's shims lead to its own keg, not the engine's.
    if mise
        || keg
            .as_ref()
            .is_some_and(|(cask, name, _)| !cask && name.eq_ignore_ascii_case("mise"))
    {
        return manual(Some(ManualVia::Mise));
    }
    if let Some((cask, name, prefix)) = keg {
        return verified_homebrew(probe, cask, name, prefix).unwrap_or(fallback);
    }
    fallback
}

#[cfg(test)]
#[path = "owner_tests.rs"]
mod tests;
