//! The repository a case runs in, made for the run.
use super::{load, Source, UseCaseError};
use std::path::{Path, PathBuf};
use std::process::Command;
use termorcharness_core::harness::placement::RUN_REPO;

pub(super) fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
        // Symlinks in fixtures are skipped on purpose.
    }
    Ok(())
}

pub(super) fn git_in(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The commit of `source` alone, in a new repository: no history, no hard
/// link into the user's object store, no hook.
pub(super) fn fetch_source(source: &Source, repo: &Path) -> Result<(), String> {
    let path = match source.repo.strip_prefix("~/") {
        Some(rest) => termorcharness_platform::home_dir()
            .ok_or("HOME inconnu")?
            .join(rest),
        None => PathBuf::from(&source.repo),
    };
    let path = termorcharness_platform::canonicalize(&path)
        .map_err(|e| format!("{} : {e}", source.repo))?;
    if source.commit.len() != 40 || !source.commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "commit complet attendu (40 caractères), pas {}",
            source.commit
        ));
    }
    std::fs::create_dir_all(repo).map_err(|e| e.to_string())?;
    let url = format!("file://{}", path.display());
    git_in(repo, &["init", "-q", "-b", "main"])?;
    git_in(
        repo,
        &[
            "fetch",
            "-q",
            "--depth",
            "1",
            "--no-tags",
            &url,
            &source.commit,
        ],
    )?;
    git_in(repo, &["checkout", "-q", "-B", "main", "FETCH_HEAD"])?;
    let head = git_in(repo, &["rev-parse", "HEAD"])?;
    if head != source.commit {
        return Err(format!("HEAD {head} au lieu de {}", source.commit));
    }
    Ok(())
}

/// Fresh git repository holding the fixture, committed once, or the commit of
/// the case's `source`.
pub fn prepare_repo(cases_dir: &Path, name: &str, run_dir: &Path) -> Result<PathBuf, UseCaseError> {
    // The only shape whose `.git` the harness accepts under its data (`check_grants`).
    let repo = run_dir.join(RUN_REPO);
    let fixture = cases_dir.join(name).join("repo");
    let fail = |e: String| UseCaseError::Repo(e);
    if let Some(source) = load(cases_dir, name)?.source {
        fetch_source(&source, &repo).map_err(fail)?;
        return Ok(repo);
    }
    if fixture.is_dir() {
        copy_tree(&fixture, &repo).map_err(|e| fail(e.to_string()))?;
    } else {
        std::fs::create_dir_all(&repo).map_err(|e| fail(e.to_string()))?;
        std::fs::write(repo.join("README.md"), format!("# {name}\n"))
            .map_err(|e| fail(e.to_string()))?;
    }
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "Fixture du cas d'usage"],
    ] {
        let output = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .env("GIT_AUTHOR_NAME", "termorcharness")
            .env("GIT_AUTHOR_EMAIL", "termorcharness@localhost")
            .env("GIT_COMMITTER_NAME", "termorcharness")
            .env("GIT_COMMITTER_EMAIL", "termorcharness@localhost")
            .output()
            .map_err(|e| fail(e.to_string()))?;
        if !output.status.success() {
            return Err(fail(String::from_utf8_lossy(&output.stderr).into_owned()));
        }
    }
    Ok(repo)
}

/// Absolute: check cells run from the worktree, and `--cases` may be relative.
pub(super) fn case_dir(cases_dir: &Path, name: &str) -> PathBuf {
    let dir = cases_dir.join(name);
    termorcharness_platform::canonicalize(&dir).unwrap_or(dir)
}
