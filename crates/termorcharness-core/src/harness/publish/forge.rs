//! Where a published branch becomes a pull request: the hosting platform read
//! from the `origin` URL (GitHub, GitLab), its "new pull request" address, and
//! a draft pull request opened by the user's own `gh` when it is signed in.
//! termorcharness never reads, stores or passes a token: `gh` uses its own login.

use std::path::Path;
use std::process::Command;
use std::time::Duration;
use termorcharness_git::publish::{output_within, redact_credentials};

/// A repository on a platform termorcharness knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Hosted {
    pub platform: Platform,
    /// `owner/repo`, or `group/subgroup/repo` on GitLab, without `.git`.
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Platform {
    GitHub,
    GitLab,
}

/// The platform and repository of a remote URL: `https://`, `ssh://` and the
/// scp-like `git@host:owner/repo.git`. Any other host, or a path with
/// characters a platform does not give a repository, is `None`.
pub(super) fn hosted(url: &str) -> Option<Hosted> {
    let (host, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let scheme = scheme.to_ascii_lowercase();
            if !matches!(
                scheme.as_str(),
                "https" | "http" | "ssh" | "git+ssh" | "ssh+git" | "git"
            ) {
                return None;
            }
            let (authority, path) = rest.split_once('/')?;
            let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
            let host = host.split_once(':').map_or(host, |(h, _)| h);
            (host, path)
        }
        None => {
            let (user_host, path) = url.split_once(':')?;
            if user_host.contains('/') || user_host.contains('\\') {
                return None;
            }
            let host = user_host.rsplit_once('@').map_or(user_host, |(_, h)| h);
            (host, path.trim_start_matches('/'))
        }
    };
    let platform = match host.to_ascii_lowercase().as_str() {
        "github.com" | "www.github.com" | "ssh.github.com" => Platform::GitHub,
        "gitlab.com" | "www.gitlab.com" | "altssh.gitlab.com" => Platform::GitLab,
        _ => return None,
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segments: Vec<&str> = path.split('/').collect();
    let named = |s: &&str| {
        !s.is_empty()
            && *s != "."
            && *s != ".."
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    let fits = match platform {
        Platform::GitHub => segments.len() == 2,
        Platform::GitLab => segments.len() >= 2,
    };
    (fits && segments.iter().all(named)).then(|| Hosted {
        platform,
        path: segments.join("/"),
    })
}

/// The platform's page that opens a pull request of `branch` against the
/// repository's default branch.
pub(super) fn compare_url(hosted: &Hosted, branch: &str) -> String {
    match hosted.platform {
        Platform::GitHub => format!(
            "https://github.com/{}/compare/{branch}?expand=1",
            hosted.path
        ),
        Platform::GitLab => format!(
            "https://gitlab.com/{}/-/merge_requests/new?merge_request%5Bsource_branch%5D={}",
            hosted.path,
            branch.replace('/', "%2F")
        ),
    }
}

/// A draft pull request of `branch` against the default branch, by the user's
/// `gh`: only when `gh auth status` says it is signed in to github.com. Never
/// through a shell, from a neutral folder, with `timeout` per command.
pub(super) fn open_draft(
    gh: &Path,
    hosted: &Hosted,
    branch: &str,
    (title, body): (&str, &str),
    timeout: Duration,
) -> Result<String, String> {
    let run = |args: &[String], what: &str| {
        let mut command = Command::new(gh);
        command
            .args(args)
            .current_dir(std::env::temp_dir())
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("NO_COLOR", "1");
        output_within(command, what, timeout).map_err(|e| e.to_string())
    };
    let status = run(
        &["auth", "status", "--hostname", "github.com"].map(String::from),
        "gh auth status",
    )?;
    if !status.status.success() {
        return Err("gh n’est pas connecté à github.com (gh auth login)".into());
    }
    let created = run(
        &[
            "pr".into(),
            "create".into(),
            "--draft".into(),
            format!("--repo=github.com/{}", hosted.path),
            format!("--head={branch}"),
            format!("--title={title}"),
            format!("--body={body}"),
        ],
        "gh pr create",
    )?;
    let said = |bytes: &[u8]| redact_credentials(String::from_utf8_lossy(bytes).trim());
    if !created.status.success() {
        return Err(format!("gh pr create : {}", said(&created.stderr)));
    }
    let stdout = said(&created.stdout);
    let prefix = format!("https://github.com/{}/pull/", hosted.path);
    stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.starts_with(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| format!("gh pr create n’a pas donné d’adresse : {stdout}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gh(path: &str) -> Option<Hosted> {
        Some(Hosted {
            platform: Platform::GitHub,
            path: path.into(),
        })
    }

    #[test]
    fn github_and_gitlab_are_read_from_https_and_ssh_forms() {
        for url in [
            "https://github.com/o/r.git",
            "https://github.com/o/r",
            "https://github.com/o/r/",
            "https://user:token@github.com/o/r.git",
            "http://www.github.com/o/r.git",
            "git@github.com:o/r.git",
            "github.com:o/r",
            "ssh://git@github.com/o/r.git",
            "ssh://git@ssh.github.com:443/o/r.git",
        ] {
            assert_eq!(hosted(url), gh("o/r"), "{url}");
        }
        let lab = Some(Hosted {
            platform: Platform::GitLab,
            path: "g/sub/r".into(),
        });
        for url in [
            "https://gitlab.com/g/sub/r.git",
            "git@gitlab.com:g/sub/r.git",
            "ssh://git@gitlab.com/g/sub/r",
        ] {
            assert_eq!(hosted(url), lab, "{url}");
        }
        for unknown in [
            "https://git.example.com/o/r.git",
            "git@bitbucket.org:o/r.git",
            "/srv/git/r.git",
            "C:\\repos\\r.git",
            "file:///srv/r.git",
            "https://github.com/o/r/extra",
            "https://github.com/o",
            "https://github.com/o/r?x=1",
            "https://github.com/../r",
            "https://github.com.evil.example/o/r",
        ] {
            assert_eq!(hosted(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn the_new_pull_request_page_of_each_platform() {
        let github = hosted("git@github.com:o/r.git").unwrap();
        assert_eq!(
            compare_url(&github, "termorcharness/fix"),
            "https://github.com/o/r/compare/termorcharness/fix?expand=1"
        );
        let gitlab = hosted("https://gitlab.com/g/sub/r.git").unwrap();
        assert_eq!(
            compare_url(&gitlab, "termorcharness/fix"),
            "https://gitlab.com/g/sub/r/-/merge_requests/new?merge_request%5Bsource_branch%5D=termorcharness%2Ffix"
        );
    }
}
