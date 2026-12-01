//! The one `git merge-tree --write-tree` both the rebase (`rebase.rs`) and the
//! combination of a plan's workers (`combine.rs`) run: the Git version it needs,
//! the merge drivers it neutralises, and how its answer is read. Each caller
//! chooses where Git runs (the project, or a worktree) and what an answer means.
//!
//! The merge always starts from a base the caller chose. Git 2.40 and newer take
//! it as `--merge-base`. Git 2.38 and 2.39 (Apple's Git on many Macs) have
//! `--write-tree` but not that option: there, each side's tree becomes a commit
//! whose single parent is the base (`commit-tree`, on no ref: unreachable objects
//! only), so the merge base Git computes is exactly that base, and the conflict
//! markers that name these commits are given the names `--merge-base` would have
//! written (`<<<<<<< <ours>`, `||||||| <base>`, `>>>>>>> <theirs>`). Both paths
//! write the same tree, byte for byte (`tests::both_paths_write_the_same_tree`).
//! 2.40 and newer keep `--merge-base`: one command, nothing to rename.

use crate::checkpoint::IDENTITY;
use crate::command::failed;
use crate::GitError;
use std::ffi::OsString;
use std::io::Write;
use std::process::{Command, Stdio};

/// The first Git with `merge-tree --write-tree` (2.38, October 2022).
pub(crate) const MERGE_TREE_MIN_GIT: (u32, u32) = (2, 38);
/// The first Git whose `merge-tree --write-tree` takes `--merge-base` (2.40, March 2023).
pub(crate) const MERGE_BASE_MIN_GIT: (u32, u32) = (2, 40);
/// Set to `synthetic`, every merge takes the 2.38 path whatever the Git: how the
/// rebase and combine suites are run once on that path with a newer Git.
pub const FORCE_SYNTHETIC_ENV: &str = "TERMORCHARNESS_GIT_MERGE_BASE";

/// How the chosen merge base reaches Git.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BaseBy {
    /// `--merge-base=<base>` (Git 2.40 and newer).
    Option,
    /// Two commits on the base, for Git 2.38 and 2.39.
    Synthetic,
}

impl BaseBy {
    /// For the Git `version` printed; `None` below [`MERGE_TREE_MIN_GIT`].
    pub(crate) fn for_version(version: (u32, u32)) -> Option<Self> {
        if version < MERGE_TREE_MIN_GIT {
            None
        } else if version < MERGE_BASE_MIN_GIT || forced_synthetic() {
            Some(Self::Synthetic)
        } else {
            Some(Self::Option)
        }
    }
}

/// How the merge base reaches the Git `make` runs, or what that Git printed
/// when it is older than [`MERGE_TREE_MIN_GIT`] or unreadable.
pub(crate) fn base_by(
    make: &dyn Fn() -> Result<Command, GitError>,
) -> Result<Result<BaseBy, String>, GitError> {
    let printed = text(run(make()?, &["version"], None)?)?;
    Ok(parse_version(&printed)
        .and_then(BaseBy::for_version)
        .ok_or(printed))
}

fn forced_synthetic() -> bool {
    std::env::var_os(FORCE_SYNTHETIC_ENV).is_some_and(|v| v == "synthetic")
}

/// Lists the merge drivers of the configuration: `key LF value NUL` records.
pub(crate) const LIST_DRIVERS: [&str; 4] = ["config", "-z", "--get-regexp", r"^merge\..*\.driver$"];

/// `(major, minor)` of `git version 2.54.0 (Apple Git-157)` or `git version 2.45.1.windows.1`.
pub(crate) fn parse_version(text: &str) -> Option<(u32, u32)> {
    let version = text.trim().strip_prefix("git version ")?;
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// Names of the merge drivers `listed` (the output of [`LIST_DRIVERS`]) declares,
/// each once. `Err` holds a name `-c` could not override (it splits at the first `=`).
pub(crate) fn merge_drivers(listed: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for record in listed.split('\0').filter(|r| !r.is_empty()) {
        let key = record.split('\n').next().unwrap_or_default();
        let Some(name) = key
            .strip_prefix("merge.")
            .and_then(|rest| rest.strip_suffix(".driver"))
        else {
            continue;
        };
        if name.contains('=') {
            return Err(name.to_owned());
        }
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

/// `-c merge.<name>.driver=false` for every driver of the configuration: a driver
/// is a command, which would run outside the sandbox on content a task chose;
/// `false` makes git count its file as a conflict and run nothing. `listed` is
/// what [`LIST_DRIVERS`] answered (exit 1 with nothing said: no driver at all);
/// `unexpected` turns a name that cannot be overridden into the caller's error.
pub(crate) fn driver_overrides(
    listed: Result<String, GitError>,
    unexpected: impl FnOnce(String) -> GitError,
) -> Result<Vec<String>, GitError> {
    let listed = match listed {
        Ok(listed) => listed,
        Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let names = merge_drivers(&listed).map_err(unexpected)?;
    Ok(names
        .into_iter()
        .flat_map(|name| ["-c".to_owned(), format!("merge.{name}.driver=false")])
        .collect())
}

/// What `merge-tree` answered: exit 0 (`clean`) or 1 (conflicts).
pub(crate) struct WrittenTree {
    pub clean: bool,
    /// The first record, as git printed it: the caller checks it is a tree id.
    pub tree: String,
    /// The conflicting paths, each once, in git's order.
    pub paths: Vec<String>,
    /// The whole command line and git's messages, for the caller's error.
    pub args: Vec<OsString>,
    pub stderr: Vec<u8>,
}

/// The three-way merge of `ours` and `theirs` (commits) from `base`:
/// `merge-tree --write-tree -z --name-only --no-messages [--merge-base=<base>]
/// --end-of-options <ours> <theirs>` with `overrides` before it, each Git run
/// made by `make` (where the caller chose, with termorcharness's filter settings).
/// Written to the object store only. Any exit but 0 and 1 is an error.
pub(crate) fn write_tree(
    make: &dyn Fn() -> Result<Command, GitError>,
    by: BaseBy,
    overrides: &[String],
    base: &str,
    ours: &str,
    theirs: &str,
) -> Result<WrittenTree, GitError> {
    match by {
        BaseBy::Option => merge_tree(make()?, overrides, Some(base), ours, theirs),
        BaseBy::Synthetic => {
            let on_base = |side: &str| {
                let tree = format!("{side}^{{tree}}");
                let args = [
                    "commit-tree",
                    "--no-gpg-sign",
                    "-p",
                    base,
                    "-m",
                    "termorcharness: merge base",
                    "--end-of-options",
                    tree.as_str(),
                ];
                let mut command = make()?;
                command.envs(IDENTITY);
                text(run(command, &args, None)?)
            };
            let (ours_on_base, theirs_on_base) = (on_base(ours)?, on_base(theirs)?);
            let mut written = merge_tree(make()?, overrides, None, &ours_on_base, &theirs_on_base)?;
            if !written.clean {
                let short = text(run(make()?, &["rev-parse", "--short", base], None)?)?;
                let labels = [
                    (b'<', ours_on_base.as_str(), ours),
                    (b'|', short.as_str(), base),
                    (b'>', theirs_on_base.as_str(), theirs),
                ];
                written.tree = relabel_tree(make, &written.tree, &written.paths, &labels)?;
            }
            Ok(written)
        }
    }
}

fn merge_tree(
    mut command: Command,
    overrides: &[String],
    base: Option<&str>,
    ours: &str,
    theirs: &str,
) -> Result<WrittenTree, GitError> {
    let mut args: Vec<OsString> = overrides.iter().map(OsString::from).collect();
    args.extend(
        [
            "merge-tree",
            "--write-tree",
            "-z",
            "--name-only",
            "--no-messages",
        ]
        .map(OsString::from),
    );
    if let Some(base) = base {
        args.push(format!("--merge-base={base}").into());
    }
    args.extend(["--end-of-options", ours, theirs].map(OsString::from));
    let output = command.args(&args).output().map_err(GitError::Spawn)?;
    let clean = match output.status.code() {
        Some(0) => true,
        Some(1) => false,
        _ => return Err(failed(&args, &output.stderr)),
    };
    // `<tree> NUL <path> NUL <path> NUL …`; messages are left out.
    let text = String::from_utf8_lossy(&output.stdout);
    let mut records = text.split('\0');
    let tree = records.next().unwrap_or_default().trim().to_owned();
    let mut paths: Vec<String> = Vec::new();
    for path in records.filter(|p| !p.is_empty()) {
        if !paths.iter().any(|known| known == path) {
            paths.push(path.to_owned());
        }
    }
    Ok(WrittenTree {
        clean,
        tree,
        paths,
        args,
        stderr: output.stderr,
    })
}

/// `command` with `args`, `stdin` given or closed; its raw output, or the error.
fn run(mut command: Command, args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, GitError> {
    command
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(GitError::Spawn)?;
    let writer = stdin.map(|bytes| {
        let bytes = bytes.to_vec();
        let mut pipe = child.stdin.take();
        std::thread::spawn(move || {
            if let Some(pipe) = pipe.as_mut() {
                let _ = pipe.write_all(&bytes);
            }
        })
    });
    let output = child.wait_with_output().map_err(GitError::Spawn)?;
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    if !output.status.success() {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        return Err(failed(&args, &output.stderr));
    }
    Ok(output.stdout)
}

fn text(stdout: Vec<u8>) -> Result<String, GitError> {
    Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
}

/// `tree` with the marker labels of the conflicting `paths` renamed: each
/// `(marker, from, to)` turns a line `<marker × 7 or more> <from>` (alone, or
/// followed by `:<path>`) into the same line naming `to`. A path whose blob has
/// no such line keeps its blob; the new tree is written through a private index.
fn relabel_tree(
    make: &dyn Fn() -> Result<Command, GitError>,
    tree: &str,
    paths: &[String],
    labels: &[(u8, &str, &str)],
) -> Result<String, GitError> {
    let index = std::env::temp_dir().join(format!(
        "termorcharness-merge-{}-{}.index",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let with_index = || -> Result<Command, GitError> {
        let mut command = make()?;
        command
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_LITERAL_PATHSPECS", "1");
        Ok(command)
    };
    let result = (|| {
        run(with_index()?, &["read-tree", tree], None)?;
        let mut args = vec!["ls-files", "-s", "-z", "--"];
        args.extend(paths.iter().map(String::as_str));
        let listed = run(with_index()?, &args, None)?;
        let mut updates: Vec<u8> = Vec::new();
        for record in listed.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            // `<mode> <id> <stage>\t<path>`
            let Some(tab) = record.iter().position(|b| *b == b'\t') else {
                continue;
            };
            let head = String::from_utf8_lossy(&record[..tab]);
            let path = &record[tab + 1..];
            let mut parts = head.split(' ');
            let (Some(mode), Some(blob)) = (parts.next(), parts.next()) else {
                continue;
            };
            if !matches!(mode, "100644" | "100755") {
                continue;
            }
            let bytes = run(make()?, &["cat-file", "blob", blob], None)?;
            let Some(renamed) = relabel(&bytes, labels) else {
                continue;
            };
            let id = text(run(
                make()?,
                &["hash-object", "-w", "--no-filters", "--stdin"],
                Some(&renamed),
            )?)?;
            updates.extend_from_slice(format!("{mode} {id}\t").as_bytes());
            updates.extend_from_slice(path);
            updates.push(0);
        }
        if updates.is_empty() {
            return Ok(tree.to_owned());
        }
        run(
            with_index()?,
            &["update-index", "-z", "--index-info"],
            Some(&updates),
        )?;
        text(run(with_index()?, &["write-tree"], None)?)
    })();
    let _ = std::fs::remove_file(&index);
    result
}

/// `bytes` with every marker line `(marker, from, to)` names renamed, `None` when none is.
fn relabel(bytes: &[u8], labels: &[(u8, &str, &str)]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut changed = false;
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        let run = line.iter().take_while(|b| Some(*b) == line.first()).count();
        let found = labels.iter().find_map(|(marker, from, to)| {
            if run < 7 || line[0] != *marker || line.get(run) != Some(&b' ') {
                return None;
            }
            let rest = &line[run + 1..];
            let after = rest.strip_prefix(from.as_bytes())?;
            matches!(after.first(), None | Some(b'\n' | b'\r' | b':')).then_some((
                run + 1,
                from.len(),
                to,
            ))
        });
        match found {
            Some((at, len, to)) => {
                out.extend_from_slice(&line[..at]);
                out.extend_from_slice(to.as_bytes());
                out.extend_from_slice(&line[at + len..]);
                changed = true;
            }
            None => out.extend_from_slice(line),
        }
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_driver_names_are_read_from_what_git_prints() {
        assert_eq!(
            parse_version("git version 2.54.0 (Apple Git-157)\n"),
            Some((2, 54))
        );
        assert_eq!(parse_version("git version 2.45.1.windows.1"), Some((2, 45)));
        assert!(parse_version("git version 2.39.5").unwrap() < MERGE_BASE_MIN_GIT);
        assert_eq!(BaseBy::for_version((2, 37)), None);
        assert_eq!(BaseBy::for_version((2, 38)), Some(BaseBy::Synthetic));
        assert_eq!(BaseBy::for_version((2, 39)), Some(BaseBy::Synthetic));
        if !forced_synthetic() {
            assert_eq!(BaseBy::for_version((2, 40)), Some(BaseBy::Option));
            assert_eq!(BaseBy::for_version((3, 0)), Some(BaseBy::Option));
        }
        assert_eq!(parse_version("hub version 2"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(
            merge_drivers(
                "merge.a.driver\nx\0merge.a.b.driver\ny\0merge.a.name\nz\0merge.a.driver\nw\0"
            )
            .unwrap(),
            ["a", "a.b"]
        );
        assert_eq!(
            merge_drivers("merge.a=b.driver\nx\0"),
            Err("a=b".to_owned())
        );
    }

    use crate::command::{command_direct, git_direct};
    use std::ffi::OsStr;
    use std::path::Path;

    fn commit(repo: &Path, files: &[(&str, &str)], parent: &str) -> String {
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git_direct(repo, ["checkout", "-q", "--detach", parent], &[]).unwrap();
        for (path, text) in files {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            match *text {
                "" => std::fs::remove_file(path).unwrap(),
                text => std::fs::write(path, text).unwrap(),
            }
        }
        git_direct(repo, ["add", "-A"], &[]).unwrap();
        git_direct(
            repo,
            ["commit", "-q", "--allow-empty", "-m", "c"],
            &identity,
        )
        .unwrap();
        git_direct(repo, ["rev-parse", "HEAD"], &[]).unwrap()
    }

    /// Every ref and reflog of the repository: what the synthetic commits must not touch.
    fn refs(repo: &Path) -> String {
        let listed = git_direct(
            repo,
            ["for-each-ref", "--format=%(refname) %(objectname)"],
            &[],
        )
        .unwrap();
        let logs =
            git_direct(repo, ["reflog", "show", "--all", "--format=%H"], &[]).unwrap_or_default();
        format!("{listed}\n{logs}")
    }

    /// Both ways of giving the base, on the same merge: same tree id (so the same
    /// bytes, markers included), same conflicts, same exit; no ref written.
    fn same(repo: &Path, base: &str, ours: &str, theirs: &str) -> WrittenTree {
        let make = || command_direct(repo);
        let before = refs(repo);
        let option = write_tree(&make, BaseBy::Option, &[], base, ours, theirs).unwrap();
        let synthetic = write_tree(&make, BaseBy::Synthetic, &[], base, ours, theirs).unwrap();
        assert_eq!(
            (option.clean, &option.tree, &option.paths),
            (synthetic.clean, &synthetic.tree, &synthetic.paths)
        );
        assert_eq!(refs(repo), before, "a synthetic commit became reachable");
        option
    }

    #[test]
    fn both_paths_write_the_same_tree() {
        let dir = tempfile::tempdir().unwrap();
        let repo = crate::tests::init_repo(dir.path());
        let root = git_direct(&repo, ["rev-parse", "HEAD"], &[]).unwrap();
        let base = commit(
            &repo,
            &[
                ("f.txt", "a\nb\nc\n"),
                ("g.txt", "1\n"),
                ("h.txt", "x\n"),
                ("big.txt", "k\n"),
            ],
            &root,
        );
        // The project moved: f changed, h removed. The task: f, g changed, h modified.
        let ours = commit(&repo, &[("f.txt", "a\nOURS\nc\n"), ("h.txt", "")], &base);
        let theirs = commit(
            &repo,
            &[
                ("f.txt", "a\nTHEIRS\nc\n"),
                ("g.txt", "2\n"),
                ("h.txt", "y\n"),
            ],
            &base,
        );
        let clean_theirs = commit(&repo, &[("g.txt", "3\n")], &base);
        let written = same(&repo, &base, &ours, &clean_theirs);
        assert!(written.clean && written.paths.is_empty());
        // Content and modify/delete conflicts, every marker style.
        for style in ["merge", "diff3", "zdiff3"] {
            git_direct(&repo, ["config", "merge.conflictStyle", style], &[]).unwrap();
            let written = same(&repo, &base, &ours, &theirs);
            assert!(!written.clean);
            assert_eq!(written.paths, ["f.txt", "h.txt"], "{style}");
            let merged = git_direct(
                &repo,
                ["cat-file", "-p", &format!("{}:f.txt", written.tree)],
                &[],
            )
            .unwrap();
            assert!(merged.contains(&format!("<<<<<<< {ours}")), "{merged}");
            assert!(merged.contains(&format!(">>>>>>> {theirs}")), "{merged}");
        }
        // A longer marker size, from the attributes of the merged tree.
        git_direct(&repo, ["config", "merge.conflictStyle", "diff3"], &[]).unwrap();
        let attributes = "*.txt conflict-marker-size=10\n";
        let ours_long = commit(&repo, &[(".gitattributes", attributes)], &ours);
        let theirs_long = commit(&repo, &[(".gitattributes", attributes)], &theirs);
        let written = same(&repo, &base, &ours_long, &theirs_long);
        let merged = git_direct(
            &repo,
            ["cat-file", "-p", &format!("{}:f.txt", written.tree)],
            &[],
        )
        .unwrap();
        assert!(
            merged.contains(&format!("<<<<<<<<<< {ours_long}")),
            "{merged}"
        );
        // A base that is not where git would start: the task's change replayed from
        // an older commit than the sides' own common one.
        let later = commit(&repo, &[("g.txt", "later\n")], &base);
        let ours_later = commit(&repo, &[("f.txt", "a\nb2\nc\n")], &later);
        let theirs_later = commit(&repo, &[("big.txt", "k2\n")], &later);
        let written = same(&repo, &base, &ours_later, &theirs_later);
        // From `base`, both sides changed g the same way: clean, g kept.
        assert!(written.clean);
    }

    #[test]
    fn only_marker_lines_naming_the_synthetic_commits_are_renamed() {
        let from = "a".repeat(40);
        let to = "b".repeat(40);
        let labels = [(b'<', from.as_str(), to.as_str())];
        let text = format!(
            "x <<<<<<< {from}\n<<<<<<< {from}\n<<<<<< {from}\n<<<<<<< {from}:p\r\n<<<<<<< {from}x\n"
        );
        let renamed = String::from_utf8(relabel(text.as_bytes(), &labels).unwrap()).unwrap();
        assert_eq!(
            renamed,
            format!(
                "x <<<<<<< {from}\n<<<<<<< {to}\n<<<<<< {from}\n<<<<<<< {to}:p\r\n<<<<<<< {from}x\n"
            )
        );
        assert_eq!(relabel(b"no marker\n", &labels), None);
    }
}
