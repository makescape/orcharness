//! Finding the interpreter, and the PATH the kernel runs with.

use std::path::{Path, PathBuf};

/// Separator of the kernel PATH.
const PATH_SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

/// Install prefix of the interpreter (`…/bin/python3` → `…`), kept readable so
/// a Python installed under a denied root (pyenv, uv in HOME) still starts. For
/// a virtual or conda environment, its own prefix (its packages) as well.
pub fn python_prefix(python: &Path) -> Vec<PathBuf> {
    let called = in_environment(python)
        .then(|| {
            python
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        })
        .flatten();
    let resolved = codeharness_platform::canonicalize(python)
        .ok()
        .and_then(|p| install_prefix(&p));
    let mut prefixes: Vec<PathBuf> = called
        .into_iter()
        .chain(resolved)
        .chain(base_prefix(python))
        .collect();
    prefixes.dedup();
    prefixes
}

/// Install prefix of a resolved interpreter: `…/bin/python3` → `…`. On Windows
/// the interpreter sits at the top of its installation.
fn install_prefix(resolved: &Path) -> Option<PathBuf> {
    let bin = resolved.parent()?;
    if cfg!(windows) {
        return Some(bin.to_path_buf());
    }
    bin.parent().map(Path::to_path_buf)
}

/// On Windows a virtual environment holds a copy of the launcher, not a link:
/// the installation it runs from is the `home` line of its `pyvenv.cfg`.
fn base_prefix(python: &Path) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let config = python.parent()?.parent()?.join("pyvenv.cfg");
    let text = std::fs::read_to_string(config).ok()?;
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "home").then(|| PathBuf::from(value.trim()))
    })
}

/// PATH of the kernel: the interpreter's own bin directory first, so that
/// `python3 -m unittest` in a subprocess uses the same Python (and the same
/// environment) as the kernel, then the declared toolchains, then `tail`.
pub(crate) fn kernel_path(python: &Path, tool_dirs: &[PathBuf], tail: &[String]) -> String {
    let bin = interpreter_bin(python);
    bin.into_iter()
        .chain(tool_dirs.iter().cloned())
        .filter_map(|dir| dir.to_str().map(str::to_owned))
        // A separator would split the entry: such a directory is left out.
        .filter(|dir| !dir.contains(PATH_SEPARATOR))
        .chain(tail.iter().cloned())
        .collect::<Vec<_>>()
        .join(PATH_SEPARATOR.encode_utf8(&mut [0; 4]))
}

/// `bin` of an environment as called (its links are what make it one),
/// otherwise the `bin` of the installation the interpreter resolves to.
fn interpreter_bin(python: &Path) -> Option<PathBuf> {
    if in_environment(python) {
        return python.parent().map(Path::to_path_buf);
    }
    codeharness_platform::canonicalize(python)
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

/// Outside a container: for an environment, the installation it is based on,
/// then the system directories.
pub(crate) fn system_path(python: &Path) -> Vec<String> {
    let resolved = in_environment(python)
        .then(|| {
            codeharness_platform::canonicalize(python)
                .ok()?
                .parent()
                .map(Path::to_path_buf)
        })
        .flatten()
        .filter(|bin| Some(bin.as_path()) != python.parent());
    resolved
        .and_then(|bin| bin.to_str().map(str::to_owned))
        .filter(|bin| !bin.contains(PATH_SEPARATOR))
        .into_iter()
        .chain(system_dirs())
        .collect()
}

/// System directories; on macOS the developer tools first, so that `git` in a cell or
/// a job runs directly instead of through its `/usr/bin` shim, which looks the tool up
/// again in every fresh `TMPDIR` (`shell_path::developer_bin`).
#[cfg(not(windows))]
fn system_dirs() -> Vec<String> {
    codeharness_platform::shell_path::developer_bin()
        .and_then(|bin| bin.to_str().map(str::to_owned))
        .filter(|bin| !bin.contains(PATH_SEPARATOR))
        .into_iter()
        .chain(["/usr/bin".to_owned(), "/bin".to_owned()])
        .collect()
}

/// System directories, then git, which cells expect to find.
#[cfg(windows)]
fn system_dirs() -> Vec<String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let programs = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_owned());
    vec![
        format!(r"{root}\System32"),
        root,
        format!(r"{programs}\Git\cmd"),
    ]
}

/// Where the interpreter [`locate_python`] found comes from: it decides whether
/// codeharness's own environment ([`crate::python_env`]) may take its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Located {
    /// `CODEHARNESS_PYTHON`: the user's choice, always kept.
    Explicit(PathBuf),
    /// The `python3` of an activated virtual or conda environment: the task's packages are there.
    Environment(PathBuf),
    /// The `python3` of a container made for the task (bench): the image's.
    Container(PathBuf),
    /// The newest Python 3 of the machine: the base of codeharness's environment.
    Machine(PathBuf),
}

impl Located {
    pub fn path(&self) -> &Path {
        match self {
            Self::Explicit(path)
            | Self::Environment(path)
            | Self::Container(path)
            | Self::Machine(path) => path,
        }
    }

    pub fn into_path(self) -> PathBuf {
        match self {
            Self::Explicit(path)
            | Self::Environment(path)
            | Self::Container(path)
            | Self::Machine(path) => path,
        }
    }
}

/// Finds a Python 3 interpreter, kept as found (never resolved through its
/// links: a virtual environment is only one when called from its own `bin`).
/// See [`locate_python`] for the order.
pub fn find_python() -> Option<PathBuf> {
    locate_python().map(Located::into_path)
}

/// Finds a Python 3 interpreter and says where it comes from:
///
/// - `CODEHARNESS_PYTHON`, when set.
/// - The `python3` a shell would run (first on PATH) when it belongs to a
///   virtual or conda environment, or when the kernel runs in a container
///   made for the task: that is the Python the task's packages are in.
/// - Otherwise the newest `python3.N` on PATH or in the usual places (GUI apps
///   get a minimal PATH, and macOS' `/usr/bin/python3` is the oldest).
pub fn locate_python() -> Option<Located> {
    if let Some(explicit) = std::env::var_os("CODEHARNESS_PYTHON") {
        return Some(PathBuf::from(explicit))
            .filter(|p| p.is_file())
            .map(Located::Explicit);
    }
    let path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let container = codeharness_sandbox::unwrapped();
    let path: Vec<PathBuf> = path
        .into_iter()
        .filter(|dir| !is_store_alias(dir))
        .collect();
    choose_python(&path, &usual_dirs(), container)
}

/// `WindowsApps` holds a stub that opens the Microsoft Store, not an interpreter.
fn is_store_alias(dir: &Path) -> bool {
    cfg!(windows) && dir.ends_with("Microsoft/WindowsApps")
}

#[cfg(not(windows))]
fn usual_dirs() -> Vec<PathBuf> {
    ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"]
        .map(PathBuf::from)
        .into()
}

/// The directories of the official installer, newest version first.
#[cfg(windows)]
fn usual_dirs() -> Vec<PathBuf> {
    let user =
        std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join(r"Programs\Python"));
    let machine = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let mut found: Vec<PathBuf> = user
        .into_iter()
        .chain(machine)
        .filter_map(|root| std::fs::read_dir(root).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| {
            dir.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("Python3"))
        })
        .collect();
    found.sort_by_key(|dir| std::cmp::Reverse(dir.file_name().map(|name| name.to_owned())));
    found
}

/// Interpreter names, by preference; the last one is the generic name.
const PYTHON_NAMES: &[&str] = if cfg!(windows) {
    &["python.exe"]
} else {
    &["python3.14", "python3.13", "python3.12", "python3"]
};

fn choose_python(path: &[PathBuf], usual: &[PathBuf], container: bool) -> Option<Located> {
    let absolute = |p: PathBuf| std::path::absolute(&p).unwrap_or(p);
    let first = path
        .iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(PYTHON_NAMES[PYTHON_NAMES.len() - 1]))
        .find(|p| p.is_file());
    if let Some(first) = first {
        if container {
            return Some(Located::Container(absolute(first)));
        }
        if in_environment(&first) {
            return Some(Located::Environment(absolute(first)));
        }
    }
    let mut dirs = path.to_vec();
    dirs.extend(usual.iter().cloned());
    PYTHON_NAMES
        .iter()
        .find_map(|name| dirs.iter().map(|d| d.join(name)).find(|p| p.is_file()))
        .map(absolute)
        .map(Located::Machine)
}

/// `bin/python3` of a virtual environment (`pyvenv.cfg`) or a conda one (`conda-meta`).
pub(crate) fn in_environment(python: &Path) -> bool {
    python
        .parent()
        .and_then(Path::parent)
        .is_some_and(|prefix| {
            prefix.join("pyvenv.cfg").is_file() || prefix.join("conda-meta").is_dir()
        })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn python_in(dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let python = dir.join("python3");
        std::fs::write(&python, "").unwrap();
        python
    }

    #[cfg(unix)]
    #[test]
    fn the_shell_python_of_an_environment_or_a_container_is_kept_as_called() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let system = root.join("usr/bin");
        python_in(&system);
        std::fs::write(system.join("python3.13"), "").unwrap();
        let venv = root.join("opt/venv");
        let venv_python = python_in(&venv.join("bin"));
        let path = vec![venv.join("bin"), system.clone()];

        // Not an environment yet: the newest Python wins, as before.
        assert_eq!(
            choose_python(&path, &[], false),
            Some(Located::Machine(system.join("python3.13")))
        );
        // In a container, the shell's python3 (first on PATH) wins.
        assert_eq!(
            choose_python(&path, &[], true),
            Some(Located::Container(venv_python.clone()))
        );
        // An activated virtual environment wins everywhere, unresolved.
        std::fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        assert_eq!(
            choose_python(&path, &[], false),
            Some(Located::Environment(venv_python.clone()))
        );
        assert_eq!(python_prefix(&venv_python)[0], venv);
        assert_eq!(interpreter_bin(&venv_python), Some(venv.join("bin")));
        // A conda environment is one too.
        let conda = root.join("opt/conda/envs/sage");
        let conda_python = python_in(&conda.join("bin"));
        std::fs::create_dir_all(conda.join("conda-meta")).unwrap();
        assert_eq!(
            choose_python(&[conda.join("bin"), system], &[], false),
            Some(Located::Environment(conda_python))
        );
    }
}
