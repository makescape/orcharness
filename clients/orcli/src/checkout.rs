//! Git in a folder where an agent works, run by orcli, outside any sandbox.
//!
//! The agent may have made the repository, or written the settings of one of its submodules, and
//! those name programs that git starts: a monitor of the files, hooks, filters, what brings an
//! object that is missing. Some are turned off by an option ([`git`]). A filter is not, whatever
//! its name: so what reads the files for their content does it with a git directory of orcli's
//! own ([`uncommitted`]), where none is declared. The user's own settings still count.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Submodules of submodules looked into; one deeper counts as changed.
const DEEPEST: usize = 16;
/// How git reads the files of this repository. None names a program: they can be repeated,
/// whoever wrote them.
const READING: &str = "^core\\.(autocrlf|eol|filemode|ignorecase|precomposeunicode|symlinks|\
                       excludesfile|attributesfile|bigfilethreshold)$";

/// Git in `folder`, for a command that reads no content of its files: what the repository names
/// does not start. It does not refresh the index either, and fetches nothing: git knows
/// `GIT_NO_LAZY_FETCH` since 2.45, the other word is enough before.
pub fn git(folder: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(folder)
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "");
    command
}

/// What `output` says, or why git gave none.
pub fn said(output: std::io::Result<Output>) -> Result<Output, String> {
    let output =
        output.map_err(|e| trf!("could not run Git: {e}", "impossible de lancer Git : {e}"))?;
    if output.status.success() {
        return Ok(output);
    }
    let error = String::from_utf8_lossy(&output.stderr);
    if error.is_empty() {
        let status = output.status;
        Err(trf!("Git failed ({status})", "Git a échoué ({status})"))
    } else {
        Err(error.trim_end().to_owned())
    }
}

/// What the checkout at a root has that no commit does.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Uncommitted {
    /// Staged, unstaged or untracked files, or a submodule at another commit.
    pub here: bool,
    /// The submodules with something of the kind in their own folder, or that cannot be read.
    pub submodules: Vec<String>,
}

impl Uncommitted {
    pub fn any(&self) -> bool {
        self.here || !self.submodules.is_empty()
    }
}

/// What is uncommitted in the checkout whose root is `root`. A filter that only its repository
/// declares does not run: its files may count as changed.
pub fn uncommitted(root: &Path) -> Result<Uncommitted, String> {
    look(root, DEEPEST)
}

fn look(root: &Path, deeper: usize) -> Result<Uncommitted, String> {
    let own = Own::of(root)?;
    let status = said(
        own.git(root)
            .args([
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                // By its commit: git would start another git there, on settings of its own.
                "--ignore-submodules=dirty",
            ])
            .output(),
    )?;
    let entries = said(own.git(root).args(["ls-files", "--stage", "-z"]).output())?;
    let mut submodules = Vec::new();
    for entry in entries.stdout.split(|byte| *byte == 0) {
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        if !entry.starts_with(b"160000 ") {
            continue;
        }
        let name = String::from_utf8_lossy(&entry[tab + 1..]).into_owned();
        let folder = root.join(&name);
        // Not checked out: an empty folder, or none.
        if !fs::read_dir(&folder).is_ok_and(|mut inside| inside.next().is_some()) {
            continue;
        }
        let known = deeper > 0
            && fs::symlink_metadata(folder.join(".git")).is_ok()
            && look(&folder, deeper - 1).is_ok_and(|inside| !inside.any());
        if !known {
            submodules.push(name);
        }
    }
    Ok(Uncommitted {
        here: !status.stdout.is_empty(),
        submodules,
    })
}

/// A git directory of orcli's own on the files of a checkout, with its index as it is now, and
/// none of its settings but [`READING`].
struct Own {
    _dir: tempfile::TempDir,
    git_dir: PathBuf,
    objects: PathBuf,
    settings: Vec<String>,
}

impl Own {
    fn of(root: &Path) -> Result<Self, String> {
        let failed = |error: std::io::Error| format!("{}: {error}", root.display());
        let paths = said(
            git(root)
                .args(["rev-parse", "--show-toplevel"])
                .args(
                    ["index", "objects", "info/exclude", "info/attributes"]
                        .map(|name| ["--git-path", name])
                        .concat(),
                )
                .output(),
        )?;
        let paths = String::from_utf8(paths.stdout).unwrap_or_default();
        let paths: Vec<PathBuf> = paths.lines().map(|path| root.join(path)).collect();
        let [top, index, objects, exclude, attributes] = paths.as_slice() else {
            return Err(trf!(
                "{}: the name of a folder of this repository cannot be read",
                "{} : le nom d’un dossier de ce dépôt est illisible",
                root.display()
            ));
        };
        // The repository of the folder itself, not one around it.
        if fs::canonicalize(top).map_err(failed)? != fs::canonicalize(root).map_err(failed)? {
            return Err(trf!(
                "{} is not the root of its repository",
                "{} n’est pas la racine de son dépôt",
                root.display()
            ));
        }
        let head = git(root)
            .args(["rev-parse", "--verify", "-q", "HEAD"])
            .output();
        // None before the first commit.
        let head = said(head).map(|output| output.stdout).unwrap_or_default();

        // Not where an agent may write, as the system's temporary folder can be.
        let mut dir = tempfile::Builder::new();
        let dir = dir.prefix("orcli-git-");
        let dir = match crate::install::home().map(|home| dir.tempdir_in(home)) {
            Ok(Ok(made)) => made,
            _ => dir.tempdir().map_err(failed)?,
        };
        let format = match head.len() > 41 {
            true => ["--object-format=sha256"].as_slice(),
            false => &[],
        };
        said(
            git(dir.path())
                .args(["init", "-q", "--template="])
                .args(format)
                .output(),
        )?;
        let own = std::path::absolute(dir.path().join(".git")).map_err(failed)?;
        if !head.is_empty() {
            fs::write(own.join("HEAD"), &head).map_err(failed)?;
        }
        fs::create_dir_all(own.join("info")).map_err(failed)?;
        let copies = [
            (index.clone(), own.join("index")),
            (exclude.clone(), own.join("info/exclude")),
            (attributes.clone(), own.join("info/attributes")),
        ];
        // An index in two parts (`core.splitIndex`) names the other one.
        let beside = index.parent().and_then(|dir| fs::read_dir(dir).ok());
        let parts = beside.into_iter().flatten().flatten().filter_map(|entry| {
            let name = entry.file_name();
            let part = name.to_string_lossy().starts_with("sharedindex.");
            part.then(|| (entry.path(), own.join(name)))
        });
        for (from, to) in copies.into_iter().chain(parts) {
            // Anything else there is not git's, and could keep the reading waiting.
            let Some(info) = fs::metadata(&from).ok().filter(fs::Metadata::is_file) else {
                continue;
            };
            fs::copy(&from, &to).map_err(failed)?;
            // Git reads again a file as recent as its index: a younger copy would hide a change.
            let copy = fs::File::options().write(true).open(&to);
            copy.and_then(|copy| copy.set_modified(info.modified()?))
                .map_err(failed)?;
        }

        let listed = git(root)
            .args(["config", "-z", "--get-regexp", READING])
            .output();
        // Exit 1 with nothing said: none is set.
        let listed = said(listed).map(|output| output.stdout).unwrap_or_default();
        let mut settings = Vec::new();
        for record in listed
            .split(|byte| *byte == 0)
            .filter(|record| !record.is_empty())
        {
            let setting = String::from_utf8_lossy(record).replacen('\n', "=", 1);
            settings.extend(["-c".to_owned(), setting]);
        }
        Ok(Self {
            _dir: dir,
            git_dir: own,
            objects: objects.clone(),
            settings,
        })
    }

    fn git(&self, root: &Path) -> Command {
        let mut command = git(root);
        command
            .args(&self.settings)
            .arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(root)
            .env("GIT_OBJECT_DIRECTORY", &self.objects);
        command
    }
}

#[cfg(test)]
mod tests;
