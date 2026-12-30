//! A task's change published as one commit on a new branch of its repository,
//! pushed to `origin` (flag `changes.publish`, owner `orcharness-kernel-core`'s
//! `harness/publish`). Plumbing only: the commit is made from the latest
//! checkpoint's tree with the task's base as its single parent, and the only
//! ref ever written is the new `refs/heads/orcharness/<slug>`. The working copy, the
//! index, HEAD and every existing branch stay as they are; checkpoint commits
//! never leave the machine. Network commands run with the user's own credential
//! helpers and SSH agent, never interactively, within a deadline, and what they
//! print reaches orcharness with any credential of a URL replaced.

use crate::command::settled_whole;
use crate::frozen::{private_dir, Git, Settled};
use crate::GitError;
use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Every published branch lives under it: never a name of the user's own.
pub const BRANCH_PREFIX: &str = "orcharness/";
const SLUG_LIMIT: usize = 64;

/// Publication failed before creating or pushing the requested branch.
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    /// A local Git command or object check failed.
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(
        "branch name refused ({0}): letters, digits, \".\", \"_\" and \"-\", 64 at most, \
         without \"..\", without \".\" or \"-\" at the start, nor \".\" or \".lock\" at the end"
    )]
    /// The requested branch slug must be changed before publication.
    InvalidBranch(String),
    /// The requested ref already exists in the local repository.
    #[error("branch {0} already exists in the project: choose another name")]
    LocalBranchExists(String),
    /// The requested ref already exists on the remote named `origin`.
    #[error("branch {0} already exists on origin: choose another name")]
    RemoteBranchExists(String),
    #[error(
        "the project has no \"origin\" remote: add it (git remote add origin ...), then try again"
    )]
    /// The repository has no remote named `origin`.
    NoOrigin,
    /// A noninteractive query of the remote failed.
    #[error("origin unreachable: {0}")]
    Remote(String),
    /// The remote exchange or `git push` failed.
    #[error("git push refused: {0}")]
    Push(String),
    /// The Git command did not finish within its time budget, in seconds.
    #[error("{0} did not answer in {1} s")]
    Timeout(String, u64),
    #[error(
        "publication refused: the repository's configuration names a program git would run \
         ({}). A task working in a folder around the project may have written it: \
         check .git/config, move this setting to your global configuration if it is yours, \
         or publish with your own git",
        .0.join(", ")
    )]
    /// Repository-local settings specify programs Git would run during publication.
    RepositoryPrograms(Vec<String>),
}

/// A branch name given by the user: refused rather than rewritten, so the
/// branch is the one they named.
pub fn validate_slug(slug: &str) -> Result<(), PublishError> {
    let valid = !slug.is_empty()
        && slug.len() <= SLUG_LIMIT
        && slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !slug.starts_with(['.', '-'])
        && !slug.ends_with('.')
        && !slug.ends_with(".lock")
        && !slug.contains("..");
    if valid {
        Ok(())
    } else {
        Err(PublishError::InvalidBranch(slug.to_owned()))
    }
}

/// The default name, from a task id (already restricted by `validate_task_id`).
pub fn slug_for_task(task_id: &str) -> String {
    let mapped: String = task_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(SLUG_LIMIT)
        .collect();
    let slug = mapped.trim_start_matches('-');
    if slug.is_empty() {
        "task".to_owned()
    } else {
        slug.to_owned()
    }
}

/// Builds the full branch ref for a slug already checked by [`validate_slug`].
pub fn branch_ref(slug: &str) -> String {
    format!("refs/heads/{BRANCH_PREFIX}{slug}")
}

/// An object id orcharness resolved itself: never taken for an option or a revision expression.
fn object_id(id: &str) -> Result<&str, GitError> {
    if matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(id)
    } else {
        Err(GitError::Failed {
            command: "publish".into(),
            stderr: format!("unexpected object id: {id}"),
        })
    }
}

/// Git for the user's repository, with their whole configuration: the system
/// file names their identity or credential helper (Apple's git sets
/// `credential.helper=osxkeychain` there). None of the commands here runs a
/// filter, which `GIT_CONFIG_NOSYSTEM` keeps out elsewhere.
fn plumbing(repo: &Path) -> Result<Git, GitError> {
    Ok(settled_whole(repo)?.into())
}

/// Whether `key` names a program git would start for `ls-remote` or `push`, or that
/// lead it to one: ssh and its proxy, a credential helper, the program that asks
/// for a password (run even without a terminal), the command run in
/// place of `git-receive-pack` or `git-upload-pack` on this machine, a remote
/// helper, the transports allowed (`ext::` runs a command), and the command
/// listing an alternate's refs. An address rewritten by `insteadOf` is not among
/// them: it leads nowhere `remote.origin.url` itself could not, and a remote on
/// this machine is reached hardened ([`on_this_machine`]).
fn names_a_program(key: &[u8]) -> bool {
    let within = |section: &[u8], names: &[&[u8]]| {
        key.starts_with(section) && names.iter().any(|name| key.ends_with(name))
    };
    let core: [&[u8]; 4] = [
        b"core.sshcommand",
        b"core.gitproxy",
        b"core.askpass",
        b"core.alternaterefscommand",
    ];
    core.contains(&key)
        || within(b"credential.", &[b"helper"])
        || within(b"remote.", &[b".receivepack", b".uploadpack", b".vcs"])
        || within(b"protocol.", &[b"allow"])
}

/// Whether git reaches `url` on this machine, by running `git-receive-pack` or
/// `git-upload-pack` itself in that repository: a path or `file://`, as git
/// tells them from an scp-like `host:path` (a `/` before the first `:`, or a
/// drive letter on Windows).
fn on_this_machine(url: &str) -> bool {
    // `<helper>::<address>`: a remote helper, as git reads it first.
    if url
        .split_once("::")
        .is_some_and(|(helper, _)| !helper.contains('/'))
    {
        return false;
    }
    if let Some((scheme, _)) = url.split_once("://") {
        return scheme.eq_ignore_ascii_case("file");
    }
    let drive = url.len() >= 2
        && url.as_bytes()[0].is_ascii_alphabetic()
        && url.as_bytes()[1] == b':'
        && cfg!(windows);
    match url.find(':') {
        None => true,
        Some(colon) => drive || url[..colon].contains('/'),
    }
}

/// The command git runs in a repository on this machine to take a push, or to
/// list its refs: that repository is the remote's, and a task working in place
/// can make one and name it `origin`. Its hooks, fsmonitor, background
/// maintenance and alternates command never run, and the branch it has checked
/// out is never written through its working copy (`updateInstead` would run its
/// filters). Quoted for the shell git runs it with.
fn hardened_remote(program: &str) -> String {
    let no_hooks = crate::command::NO_HOOKS;
    format!(
        "git -c {no_hooks} -c core.fsmonitor=false -c gc.auto=0 -c maintenance.auto=false \
         -c receive.autogc=false -c receive.denyCurrentBranch=refuse \
         -c core.alternateRefsCommand= {program}"
    )
}

/// [`hardened_remote`] for a push, which also refuses a repository whose own configuration
/// declares hooks (`hook.<name>.command`, git 2.54): no option turns off one whose name is not
/// known here, and only git knows where it finds that repository. A function of the shell, given
/// its address; the places are those `receive-pack` tries, in its order.
///
/// `own`, an empty directory of orcharness's own, stands for the common directory of that
/// repository, with a copy of its settings: what is looked at is what `receive-pack` follows
/// ([`crate::frozen`]). Settings in another file are refused, since that one could change. Not on
/// Windows, for want of links.
fn hardened_receive(own: &Path) -> String {
    let receive = hardened_remote("receive-pack");
    let declares = "refused: the configuration of this repository declares hooks";
    let look = if cfg!(unix) {
        let own = own.display().to_string().replace('\'', r"'\''");
        format!(
            "common=$(git --git-dir=\"$at\" rev-parse --path-format=absolute --git-common-dir) \
             && cp \"$common/config\" '{own}/config' || return 1; \
             for name in HEAD objects refs packed-refs logs info shallow worktrees reftable; do \
             ln -s \"$common/$name\" '{own}/'\"$name\" || return 1; done; \
             git config --file '{own}/config' --get-regexp '^(hook|include|includeif)[.]' \
             >/dev/null; [ $? -eq 1 ] || {{ \
             echo '{declares}, or includes another file' >&2; return 1; }}; \
             git config --file '{own}/config' --unset-all extensions.worktreeConfig; \
             GIT_COMMON_DIR='{own}' {receive} \"$at\"; return;"
        )
    } else {
        format!(
            "if git --git-dir=\"$at\" config --show-scope --get-regexp '^hook[.]' \
             | grep -E '^(local|worktree)' >/dev/null; then \
             echo '{declares}' >&2; return 1; fi; \
             {receive} \"$at\"; return;"
        )
    };
    format!(
        "receive() {{ \
         for at in \"$1/.git\" \"$1\" \"$1.git/.git\" \"$1.git\"; do \
         git --git-dir=\"$at\" rev-parse --git-dir >/dev/null 2>&1 || continue; \
         {look} \
         done; \
         echo 'there is no repository there' >&2; return 1; }}; receive"
    )
}

/// `--receive-pack` or `--upload-pack` with [`hardened_remote`] when `origin`, as
/// the command would reach it, is on this machine; nothing otherwise.
/// `own`: for [`hardened_receive`], when the command pushes.
fn remote_program(settled: &Settled, own: Option<&Path>) -> Result<Vec<String>, PublishError> {
    let args: &[&str] = match own.is_some() {
        true => &["remote", "get-url", "--push", "--end-of-options", "origin"],
        false => &["remote", "get-url", "--end-of-options", "origin"],
    };
    let url = checked(args, asked(settled, args)?)?;
    if !on_this_machine(&url) {
        return Ok(Vec::new());
    }
    Ok(vec![match own {
        Some(own) => format!("--receive-pack={}", hardened_receive(own)),
        None => format!("--upload-pack={}", hardened_remote("upload-pack")),
    }])
}

/// The keys the repository's own files set (`local`, `worktree`, and what they
/// include), from the `scope NUL key LF value NUL` records of those that
/// [`names_a_program`], once each in order. The system and global files are the user's: a
/// task cannot write them.
fn repository_programs_in(listed: &[u8]) -> Vec<String> {
    let mut fields = listed.split(|b| *b == 0);
    let mut keys: Vec<String> = Vec::new();
    while let (Some(scope), Some(record)) = (fields.next(), fields.next()) {
        if !matches!(scope, b"local" | b"worktree") {
            continue;
        }
        let key = record.split(|b| *b == b'\n').next().unwrap_or_default();
        let key = String::from_utf8_lossy(key).into_owned();
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// Refused when the repository's configuration names a program git would start
/// on the network: a task working in place on a folder around the project can
/// write that file, and the command would run it outside the sandbox. The commands
/// of what it gives follow the settings it looked at, whatever the file says since.
pub(crate) fn without_repository_programs(repo: &Path) -> Result<Settled, PublishError> {
    let settled = settled_whole(repo)?;
    let keys = repository_programs_in(&settled.listing.of(names_a_program));
    match keys.is_empty() {
        true => Ok(settled),
        false => Err(PublishError::RepositoryPrograms(keys)),
    }
}

/// A command of `settled` that reaches the network, which [`bare`] closes to the others.
///
/// [`bare`]: crate::command::bare
pub(crate) fn networked(settled: &Settled) -> Command {
    let mut command = settled.command();
    command
        .env_remove("GIT_CONFIG_NOSYSTEM")
        .env_remove("GIT_ALLOW_PROTOCOL");
    command
}

fn local(repo: &Path, args: &[&str]) -> Result<Output, GitError> {
    asked(&settled_whole(repo)?, args)
}

fn asked(settled: &Settled, args: &[&str]) -> Result<Output, GitError> {
    networked(settled)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(GitError::Spawn)
}

fn checked(args: &[&str], output: Output) -> Result<String, GitError> {
    if !output.status.success() {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        return Err(GitError::Failed {
            command: args
                .iter()
                .map(|a| a.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" "),
            stderr: redact_credentials(String::from_utf8_lossy(&output.stderr).trim()),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The tree of `commit`.
pub fn tree_of(repo: &Path, commit: &str) -> Result<String, GitError> {
    let spec = format!("{}^{{tree}}", object_id(commit)?);
    let args = ["rev-parse", "--verify", "--quiet", spec.as_str()];
    checked(&args, local(repo, &args)?)
}

/// Paths that differ between `base` and `commit`.
pub fn changed_files(repo: &Path, base: &str, commit: &str) -> Result<Vec<String>, GitError> {
    let args = [
        "diff",
        "--name-only",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        object_id(base)?,
        object_id(commit)?,
    ];
    let listed = checked(&args, local(repo, &args)?)?;
    Ok(listed
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect())
}

/// A path the change adds or modifies, and the object it publishes there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedEntry {
    /// Path relative to the root of the published tree.
    pub path: String,
    /// `100644`, `100755`, `120000` (a link: its target is the blob), `160000` (a submodule).
    pub mode: String,
    /// The new object: a blob, or a commit for a submodule (`160000`), never read.
    pub object: String,
    /// The blob the path held at the base, for a modification of a file or a link:
    /// `None` for an addition, and for what was a submodule there.
    pub base: Option<String>,
}

impl ChangedEntry {
    /// A submodule's entry is a commit of another repository: no content of it is pushed.
    pub fn is_blob(&self) -> bool {
        self.mode != "160000"
    }
}

/// What `commit` adds or modifies against `base` (a type change included), every
/// entry once, renames as an addition: what a push would make readable on the remote.
/// Deletions publish nothing and are left out.
pub fn added_or_modified(
    repo: &Path,
    base: &str,
    commit: &str,
) -> Result<Vec<ChangedEntry>, GitError> {
    let args = [
        "diff-tree",
        "-r",
        "-z",
        "--no-renames",
        "--diff-filter=AMT",
        object_id(base)?,
        object_id(commit)?,
    ];
    let output = local(repo, &args)?;
    if !output.status.success() {
        checked(&args, output)?;
        return Ok(Vec::new());
    }
    parse_raw_diff(&output.stdout)
}

/// `:<old mode> <new mode> <old id> <new id> <status>\0<path>\0`, repeated.
fn parse_raw_diff(raw: &[u8]) -> Result<Vec<ChangedEntry>, GitError> {
    let unexpected = |what: &str| GitError::Failed {
        command: "diff-tree".into(),
        stderr: format!("unexpected output: {what}"),
    };
    let mut fields = raw.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut entries = Vec::new();
    while let Some(head) = fields.next() {
        let head = String::from_utf8_lossy(head);
        let path = fields.next().ok_or_else(|| unexpected("path missing"))?;
        let parts: Vec<&str> = head.trim_start_matches(':').split(' ').collect();
        let [old_mode, mode, old_object, object, _status] = parts.as_slice() else {
            return Err(unexpected(&head));
        };
        // `000000` and an id of zeros: the path did not exist at the base.
        let had_blob =
            !matches!(*old_mode, "000000" | "160000") && old_object.bytes().any(|b| b != b'0');
        entries.push(ChangedEntry {
            path: String::from_utf8_lossy(path).into_owned(),
            mode: (*mode).to_owned(),
            object: object_id(object)?.to_owned(),
            base: match had_blob {
                true => Some(object_id(old_object)?.to_owned()),
                false => None,
            },
        });
    }
    Ok(entries)
}

/// Whether `commit` is already on `origin` as far as this repository knows: a
/// remote-tracking branch of `origin` contains it. Those references are written by a
/// fetch or a push only, so what they contain was readable there; nothing is asked of
/// the network. `false` when `origin` was never fetched nor pushed to.
pub fn on_origin(repo: &Path, commit: &str) -> Result<bool, GitError> {
    let args = [
        "for-each-ref",
        "--count=1",
        "--format=%(refname)",
        "--contains",
        object_id(commit)?,
        "refs/remotes/origin/",
    ];
    Ok(!checked(&args, local(repo, &args)?)?.is_empty())
}

/// What [`read_blobs`] got through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobsRead {
    /// Every blob was read to its end, or as far as `visit` wanted.
    All,
    /// The deadline passed: blobs from this index on were not read (the one at
    /// this index perhaps in part).
    Stopped(usize),
}

/// Reads `blobs` (object ids) from `repo` with one `git cat-file --batch`, no
/// filter or conversion: the bytes the push sends. `visit(index, chunk)` gets
/// each blob in chunks of at most `chunk` bytes, in order, and an empty chunk
/// at its end; it answers whether it wants more of this blob (the rest is
/// skipped). A missing object is an error. Past `deadline`, git is stopped.
pub fn read_blobs(
    repo: &Path,
    blobs: &[String],
    chunk: usize,
    deadline: Instant,
    visit: &mut dyn FnMut(usize, &[u8]) -> bool,
) -> Result<BlobsRead, GitError> {
    use std::io::{BufRead, BufReader, Write};
    if blobs.is_empty() {
        return Ok(BlobsRead::All);
    }
    let mut ids = String::new();
    for blob in blobs {
        ids.push_str(object_id(blob)?);
        ids.push('\n');
    }
    let mut command = plumbing(repo)?;
    command
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().map_err(GitError::Spawn)?;
    let mut stdin = child.stdin.take();
    let writer = std::thread::spawn(move || {
        if let Some(stdin) = stdin.as_mut() {
            let _ = stdin.write_all(ids.as_bytes());
        }
    });
    let failed = |stderr: String| GitError::Failed {
        command: "cat-file --batch".into(),
        stderr,
    };
    let result = (|| {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| failed("no output".into()))?;
        let mut reader = BufReader::with_capacity(chunk.max(8192), stdout);
        let mut buffer = vec![0u8; chunk.max(1)];
        for (index, blob) in blobs.iter().enumerate() {
            if Instant::now() >= deadline {
                return Ok(BlobsRead::Stopped(index));
            }
            let mut header = String::new();
            reader.read_line(&mut header).map_err(GitError::Spawn)?;
            let parts: Vec<&str> = header.trim_end().split(' ').collect();
            let size: u64 = match parts.as_slice() {
                [id, "blob", size] if id == blob => size
                    .parse()
                    .map_err(|_| failed(format!("unreadable header: {header}")))?,
                _ => {
                    return Err(failed(format!(
                        "object {blob} unreadable: {}",
                        header.trim()
                    )))
                }
            };
            let mut left = size;
            let mut wanted = true;
            while left > 0 {
                if Instant::now() >= deadline {
                    return Ok(BlobsRead::Stopped(index));
                }
                let take = left.min(buffer.len() as u64) as usize;
                reader
                    .read_exact(&mut buffer[..take])
                    .map_err(GitError::Spawn)?;
                left -= take as u64;
                if wanted {
                    wanted = visit(index, &buffer[..take]);
                }
            }
            if wanted {
                visit(index, &[]);
            }
            // The newline after each object.
            let mut newline = [0u8; 1];
            reader.read_exact(&mut newline).map_err(GitError::Spawn)?;
        }
        Ok(BlobsRead::All)
    })();
    // Done, failed or past the deadline: git has nothing more to say to us.
    let _ = child.kill();
    let _ = child.wait();
    let _ = writer.join();
    result
}

/// One commit of `tree` whose only parent is `parent`. Author, committer and
/// signing are the user's, as git resolves them; a signing program that asks
/// for a passphrase gets no terminal and `timeout` at most.
pub fn commit_change(
    repo: &Path,
    tree: &str,
    parent: &str,
    message: &str,
    timeout: Duration,
) -> Result<String, PublishError> {
    let args = [
        "commit-tree",
        "-p",
        object_id(parent)?,
        "-m",
        message,
        object_id(tree)?,
    ];
    let settled = settled_whole(repo)?;
    let mut command = networked(&settled);
    command.args(args);
    let output = output_within(command, "git commit-tree", timeout)?;
    Ok(checked(&args[..1], output)?)
}

/// Whether the project has this branch already.
pub fn local_branch_exists(repo: &Path, reference: &str) -> Result<bool, GitError> {
    let args = ["show-ref", "--verify", "--quiet", reference];
    let output = local(repo, &args)?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => checked(&args, output).map(|_| false),
    }
}

/// Creates `reference` at `commit`, only if it does not exist: never an overwrite,
/// even of a branch made a moment ago by someone else.
pub fn create_branch(repo: &Path, reference: &str, commit: &str) -> Result<(), PublishError> {
    if local_branch_exists(repo, reference)? {
        return Err(PublishError::LocalBranchExists(short_branch(reference)));
    }
    let args = [
        "update-ref",
        "-m",
        "orcharness: publication",
        "--end-of-options",
        reference,
        object_id(commit)?,
        "",
    ];
    checked(&args, local(repo, &args)?)?;
    Ok(())
}

/// Removes `reference` if it still points at `commit`: what orcharness just made, nothing else.
pub fn remove_branch(repo: &Path, reference: &str, commit: &str) -> Result<(), GitError> {
    let args = [
        "update-ref",
        "-d",
        "--end-of-options",
        reference,
        object_id(commit)?,
    ];
    checked(&args, local(repo, &args)?).map(drop)
}

/// The URL `origin` fetches from, `insteadOf` applied; `NoOrigin` when the project has none.
/// Refused, before anything is written, when the repository names a program the
/// publication would run ([`without_repository_programs`]).
pub fn origin_url(repo: &Path) -> Result<String, PublishError> {
    let settled = without_repository_programs(repo)?;
    let args = ["config", "--get", "remote.origin.url"];
    let output = asked(&settled, &args)?;
    if output.status.code() == Some(1) {
        return Err(PublishError::NoOrigin);
    }
    checked(&args, output)?;
    let args = ["remote", "get-url", "--end-of-options", "origin"];
    Ok(checked(&args, asked(&settled, &args)?)?)
}

/// Whether `origin` already has `reference`, asked over the network.
pub fn remote_branch_exists(
    repo: &Path,
    reference: &str,
    timeout: Duration,
) -> Result<bool, PublishError> {
    let settled = without_repository_programs(repo)?;
    let mut command = networked(&settled);
    command
        .args(["ls-remote", "--refs"])
        .args(remote_program(&settled, None)?)
        .args(["--end-of-options", "origin", reference]);
    let output = output_within(command, "git ls-remote origin", timeout)?;
    if !output.status.success() {
        return Err(PublishError::Remote(git_message(&output)));
    }
    // A pattern matches the end of a name: only the exact ref counts.
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.split('\t').nth(1) == Some(reference)))
}

/// Pushes `reference` alone to the same name on `origin`: never forced, no
/// tag, no submodule, no hook, no signed push.
pub fn push_branch(repo: &Path, reference: &str, timeout: Duration) -> Result<(), PublishError> {
    let settled = without_repository_programs(repo)?;
    let refspec = format!("{reference}:{reference}");
    let own = private_dir().map_err(GitError::Spawn)?;
    let mut command = networked(&settled);
    command
        .args([
            "push",
            "--porcelain",
            "--no-verify",
            "--no-follow-tags",
            "--no-signed",
            "--recurse-submodules=no",
        ])
        .args(remote_program(&settled, Some(own.path()))?)
        .args(["--end-of-options", "origin", refspec.as_str()]);
    let output = output_within(command, "git push origin", timeout)?;
    // `--porcelain` marks a rejected ref with `!`.
    let rejected = String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.starts_with('!'));
    if !output.status.success() || rejected {
        return Err(PublishError::Push(git_message(&output)));
    }
    Ok(())
}

pub(crate) fn git_message(output: &Output) -> String {
    let mut text = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if text.is_empty() {
        text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    }
    if text.is_empty() {
        text = format!("exit code {:?}", output.status.code());
    }
    redact_credentials(&text)
}

fn short_branch(reference: &str) -> String {
    reference
        .strip_prefix("refs/heads/")
        .unwrap_or(reference)
        .to_owned()
}

/// No prompt waits for an answer nobody gives: no askpass program, no terminal
/// prompt, no credential manager dialog, and on Unix no controlling terminal
/// (a new session), so ssh cannot ask for a passphrase or a host key either.
/// The user's credential helpers and SSH agent still answer.
pub fn non_interactive(command: &mut Command) {
    command
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        // Empty rather than absent: git then asks neither `core.askPass` nor `SSH_ASKPASS`.
        .env("GIT_ASKPASS", "")
        .env_remove("SSH_ASKPASS")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GCM_INTERACTIVE", "never")
        .env("GH_PROMPT_DISABLED", "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and touches no memory of the parent.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

/// Runs `command` non-interactively ([`non_interactive`]) and waits `timeout` at
/// most; past it, the command and on Unix its whole session (ssh, helpers) is
/// killed. Output still held by a surviving grandchild is not waited for.
pub fn output_within(
    command: Command,
    what: &str,
    timeout: Duration,
) -> Result<Output, PublishError> {
    let bounds = Bounds {
        timeout,
        output: u64::MAX,
        input: None,
        keep: &mut || true,
    };
    bounded(command, bounds).map_err(|cut| match cut {
        Cut::Spawn(error) => GitError::Spawn(error).into(),
        Cut::Timeout | Cut::Stopped | Cut::Output => {
            PublishError::Timeout(what.to_owned(), timeout.as_secs())
        }
    })
}

/// What a command may take before it is killed.
pub(crate) struct Bounds<'a> {
    pub timeout: Duration,
    /// Bytes of its standard output.
    pub output: u64,
    /// Given on its standard input, which is closed without any.
    pub input: Option<Vec<u8>>,
    /// Asked again and again while it runs: `false` ends it.
    pub keep: &'a mut dyn FnMut() -> bool,
}

/// Why a command did not end by itself.
#[derive(Debug)]
pub(crate) enum Cut {
    Spawn(std::io::Error),
    Timeout,
    Stopped,
    Output,
}

/// `command`, non-interactive, within `bounds`.
pub(crate) fn bounded(mut command: Command, bounds: Bounds<'_>) -> Result<Output, Cut> {
    non_interactive(&mut command);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if bounds.input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().map_err(Cut::Spawn)?;
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), bounds.input) {
        std::thread::spawn(move || {
            let _ = std::io::Write::write_all(&mut stdin, &input);
        });
    }
    let (sender, received) = mpsc::channel();
    for (index, pipe) in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .enumerate()
    {
        let sender = sender.clone();
        let limit = match index {
            0 => bounds.output,
            _ => u64::MAX,
        };
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut over = false;
            if let Some(pipe) = pipe {
                let mut pipe = pipe.take(limit);
                let _ = pipe.read_to_end(&mut bytes);
                // One byte more is one too many; read on, it would block a command that has none.
                over = bytes.len() as u64 == limit
                    && matches!(pipe.into_inner().read(&mut [0]), Ok(1..));
            }
            let _ = sender.send((index, bytes, over));
        });
    }
    drop(sender);
    let deadline = Instant::now() + bounds.timeout;
    let mut outputs = [None, None];
    let status = loop {
        if let Ok((index, bytes, over)) = received.try_recv() {
            if over {
                stop(&mut child);
                return Err(Cut::Output);
            }
            outputs[index] = Some(bytes);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if !(bounds.keep)() => {
                stop(&mut child);
                return Err(Cut::Stopped);
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                stop(&mut child);
                return Err(Cut::Timeout);
            }
            Err(error) => {
                stop(&mut child);
                return Err(Cut::Spawn(error));
            }
        }
    };
    // A little past the deadline for pipes a finished command left to a grandchild.
    let grace = deadline.max(Instant::now()) + Duration::from_millis(200);
    while outputs.iter().any(Option::is_none) {
        let left = grace.saturating_duration_since(Instant::now());
        match received.recv_timeout(left) {
            Ok((_, _, true)) => return Err(Cut::Output),
            Ok((index, bytes, false)) => outputs[index] = Some(bytes),
            Err(_) => break,
        }
    }
    let [stdout, stderr] = outputs.map(Option::unwrap_or_default);
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn stop(child: &mut Child) {
    #[cfg(unix)]
    // SAFETY: the child leads its own session (setsid); not yet reaped, its id
    // cannot have been given to another process group.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// `text` with the userinfo of every `scheme://user:secret@host` replaced by `***`.
pub fn redact_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| {
                c == '/' || c.is_whitespace() || matches!(c, '\'' | '"' | '<' | '>' | '`')
            })
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(index) => {
                out.push_str("***@");
                out.push_str(&authority[index + 1..]);
            }
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// A remote URL as orcharness may show or journal it: no userinfo at all, a user
/// name of an scp-like address (`git@host:path`) included.
pub fn display_url(url: &str) -> String {
    if let Some(at) = url.find("://") {
        let (scheme, tail) = url.split_at(at + 3);
        let end = tail.find('/').unwrap_or(tail.len());
        let authority = &tail[..end];
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        return format!("{scheme}{host}{}", &tail[end..]);
    }
    match url.split_once(':') {
        Some((user_host, path)) if !user_host.contains('/') => {
            let host = user_host.rsplit_once('@').map_or(user_host, |(_, h)| h);
            format!("{host}:{path}")
        }
        _ => redact_credentials(url),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_name_is_refused_rather_than_rewritten() {
        for good in ["fix-login", "v1.2", "a_b", "desk-1731500000000", "A"] {
            assert!(validate_slug(good).is_ok(), "{good}");
        }
        let long = "a".repeat(65);
        for bad in [
            "", "-x", ".x", "x.", "x.lock", "a..b", "a/b", "a b", "a~b", "a^b", "a:b", "a\\b", "é",
            "@{u}", "a*", "x?", &long,
        ] {
            assert!(validate_slug(bad).is_err(), "{bad}");
        }
        assert_eq!(slug_for_task("desk-1731.A"), "desk-1731-a");
        assert_eq!(slug_for_task("..."), "task");
        assert!(validate_slug(&slug_for_task("Desk_42")).is_ok());
        assert_eq!(branch_ref("x"), "refs/heads/orcharness/x");
    }

    #[test]
    fn credentials_never_survive_in_a_message_or_a_displayed_url() {
        let said = "fatal: unable to access 'https://kevin:ghp_secret123@github.com/o/r.git/': 403";
        let redacted = redact_credentials(said);
        assert!(!redacted.contains("ghp_secret123"), "{redacted}");
        assert!(!redacted.contains("kevin"), "{redacted}");
        assert!(redacted.contains("https://***@github.com/o/r.git/"));
        assert_eq!(redact_credentials("no url here"), "no url here");
        assert_eq!(
            redact_credentials("ssh://git@h:22/p and http://u:p@x"),
            "ssh://***@h:22/p and http://***@x"
        );
        assert_eq!(
            display_url("https://user:tok@github.com/o/r.git"),
            "https://github.com/o/r.git"
        );
        assert_eq!(display_url("git@github.com:o/r.git"), "github.com:o/r.git");
        assert_eq!(display_url("/srv/git/r.git"), "/srv/git/r.git");
        assert_eq!(display_url("C:/repos/r.git"), "C:/repos/r.git");
    }

    /// A project whose `origin` is a bare repository beside it, and a commit to publish.
    fn published_project(dir: &Path) -> (std::path::PathBuf, String) {
        let repo = crate::tests::init_repo(dir);
        let origin = dir.join("origin.git");
        let git = |args: &[&str]| crate::command::git_direct(&repo, args, &[]).unwrap();
        git(&["init", "-q", "--bare", origin.to_str().unwrap()]);
        git(&["remote", "add", "origin", origin.to_str().unwrap()]);
        let commit = git(&["rev-parse", "HEAD"]);
        (repo, commit)
    }

    /// A task working in place on a folder around the project can write its
    /// configuration: what it names there must not run when the user publishes.
    #[test]
    fn a_program_the_repository_names_never_runs_at_publication() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, commit) = published_project(dir.path());
        let ran = dir.path().join("ran");
        // Whatever git appends to it, the program leaves `ran`.
        let spy = format!(
            "sh -c 'echo ran > \"{}\"' spy",
            ran.to_string_lossy().replace('\\', "/")
        );
        let config = |args: &[&str]| crate::command::git_direct(&repo, args, &[]).unwrap();
        let timeout = Duration::from_secs(60);
        let reference = branch_ref("x");
        create_branch(&repo, &reference, &commit).unwrap();
        let included = dir.path().join("task.config");
        let included = included.to_string_lossy().replace('\\', "/");
        let settings: [&[(&str, &str)]; 5] = [
            // Run in place of `git-receive-pack` for an `origin` on this machine.
            &[("remote.origin.receivepack", &spy)],
            &[("remote.origin.uploadpack", &spy)],
            // An address rewritten to ssh, which runs the repository's ssh.
            &[
                ("url.ssh://git@h.invalid/.insteadOf", "/"),
                ("core.sshCommand", &spy),
            ],
            // Asked for the password of an address that wants one.
            &[("core.askPass", &spy)],
            // Through a file the repository includes.
            &[("include.path", &included)],
        ];
        // A helper runs for an address that asks for credentials: its ssh here.
        let helper = format!("[core]\n\tsshCommand = {spy}\n[credential]\n\thelper = !{spy}\n");
        std::fs::write(&included, helper).unwrap();
        for setting in settings {
            for (key, value) in setting {
                config(&["config", key, value]);
            }
            for result in [
                origin_url(&repo).map(drop),
                remote_branch_exists(&repo, &reference, timeout).map(drop),
                push_branch(&repo, &reference, timeout),
            ] {
                let error = result.unwrap_err();
                assert!(
                    matches!(error, PublishError::RepositoryPrograms(_)),
                    "{setting:?}: {error}"
                );
            }
            assert!(!ran.exists(), "{setting:?} ran");
            for (key, _) in setting {
                config(&["config", "--unset", key]);
            }
        }
        // Without them, the same push goes through, and the hooks of the
        // repository it reaches on this machine, which a task can make and name
        // `origin`, run neither.
        let hooks = dir.path().join("origin.git/hooks");
        let hook = format!("#!/bin/sh\n{spy}\n");
        for name in [
            "pre-receive",
            "update",
            "post-receive",
            "post-update",
            "reference-transaction",
        ] {
            std::fs::write(hooks.join(name), &hook).unwrap();
        }
        assert!(!remote_branch_exists(&repo, &reference, timeout).unwrap());
        push_branch(&repo, &reference, timeout).unwrap();
        assert!(remote_branch_exists(&repo, &reference, timeout).unwrap());
        assert!(!ran.exists(), "a hook of origin ran");

        // A remote with a working copy, the pushed branch checked out there:
        // refused rather than written through its filters.
        let checkout = dir.path().join("checkout");
        let there = |args: &[&str]| crate::command::git_direct(&checkout, args, &[]).unwrap();
        std::fs::create_dir(&checkout).unwrap();
        there(&["init", "-q"]);
        there(&["config", "receive.denyCurrentBranch", "updateInstead"]);
        there(&["config", "filter.own.smudge", &spy]);
        there(&["symbolic-ref", "HEAD", "refs/heads/orcharness/y"]);
        std::fs::write(checkout.join(".git/info/attributes"), "* filter=own\n").unwrap();
        config(&["remote", "set-url", "origin", checkout.to_str().unwrap()]);
        let reference = branch_ref("y");
        create_branch(&repo, &reference, &commit).unwrap();
        assert!(matches!(
            push_branch(&repo, &reference, timeout),
            Err(PublishError::Push(_))
        ));
        assert!(!ran.exists(), "a filter of origin ran");
    }

    /// `core.hooksPath` leaves those a configuration declares (git 2.54): a repository on this
    /// machine that has some takes no push.
    #[test]
    fn a_hook_the_configuration_of_origin_declares_never_runs() {
        let dir = tempfile::tempdir().unwrap();
        // The shell of git reads this name.
        let place = dir.path().join("it's a \"place\"; $(false)");
        std::fs::create_dir(&place).unwrap();
        let (repo, commit) = published_project(match cfg!(windows) {
            true => dir.path(),
            false => &place,
        });
        let origin = repo.with_file_name("origin.git");
        let ran = dir.path().join("ran");
        let command = format!("touch '{}'", ran.to_string_lossy().replace('\\', "/"));
        let git = |at: &Path, args: &[&str]| crate::command::git_direct(at, args, &[]).unwrap();
        let events = [
            "pre-receive",
            "update",
            "post-receive",
            "reference-transaction",
        ];
        for event in events {
            git(
                &origin,
                &["config", &format!("hook.own-{event}.event"), event],
            );
            git(
                &origin,
                &["config", &format!("hook.own-{event}.command"), &command],
            );
        }
        let timeout = Duration::from_secs(60);
        let reference = branch_ref("x");
        create_branch(&repo, &reference, &commit).unwrap();
        // Without its suffix too, as git finds it.
        let bare = repo.with_file_name("origin");
        for address in [&origin, &bare] {
            git(
                &repo,
                &["remote", "set-url", "origin", address.to_str().unwrap()],
            );
            let error = push_branch(&repo, &reference, timeout).unwrap_err();
            assert!(error.to_string().contains("declares hooks"), "{error}");
            assert!(!remote_branch_exists(&repo, &reference, timeout).unwrap());
        }
        assert!(!ran.exists(), "a hook of origin ran");
        for event in events {
            git(
                &origin,
                &["config", "--remove-section", &format!("hook.own-{event}")],
            );
        }
        push_branch(&repo, &reference, timeout).unwrap();
        assert!(remote_branch_exists(&repo, &reference, timeout).unwrap());
        // One with a working copy, and another folder that is no repository.
        let checkout = repo.with_file_name("checkout");
        git(&repo, &["init", "-q", checkout.to_str().unwrap()]);
        git(
            &repo,
            &["remote", "set-url", "origin", checkout.to_str().unwrap()],
        );
        push_branch(&repo, &reference, timeout).unwrap();
        assert!(remote_branch_exists(&repo, &reference, timeout).unwrap());
        git(
            &repo,
            &["remote", "set-url", "origin", dir.path().to_str().unwrap()],
        );
        assert!(push_branch(&repo, &reference, timeout).is_err());
        assert!(!ran.exists(), "a hook of origin ran");
    }

    #[test]
    fn a_remote_on_this_machine_is_told_from_one_reached_by_network() {
        for local in [
            "/srv/r.git",
            "./r",
            "r",
            "file:///srv/r.git",
            "FILE://h/r",
            "a/b:c",
        ] {
            assert!(on_this_machine(local), "{local}");
        }
        for remote in [
            "git@github.com:o/r.git",
            "github.com:o/r",
            "https://github.com/o/r.git",
            "ssh://git@h/r",
            "ext::sh -c x",
            "x::y",
        ] {
            assert!(!on_this_machine(remote), "{remote}");
        }
        assert_eq!(on_this_machine("C:/repos/r.git"), cfg!(windows));
    }

    #[test]
    fn the_programs_of_the_repository_are_told_from_the_user_s() {
        let listed = |records: &[(&str, &str)]| -> Vec<u8> {
            records
                .iter()
                .flat_map(|(scope, record)| format!("{scope}\0{record}\0").into_bytes())
                .collect()
        };
        let programs = |records: &[(&str, &str)]| repository_programs_in(&listed(records));
        // The user's own files name their programs.
        for scope in ["system", "global", "command"] {
            assert!(programs(&[(scope, "core.sshcommand\nssh -i k")]).is_empty());
        }
        assert_eq!(
            programs(&[
                ("local", "core.sshcommand\nssh -i k"),
                ("worktree", "credential.https://h.helper\n!x"),
                ("local", "remote.origin.receivepack\nx"),
                ("local", "core.sshcommand\nssh -i other"),
                ("global", "credential.helper\nmanager"),
            ]),
            [
                "core.sshcommand",
                "credential.https://h.helper",
                "remote.origin.receivepack"
            ]
        );
        assert!(programs(&[]).is_empty());
    }

    #[test]
    fn a_command_past_its_deadline_is_killed() {
        if cfg!(windows) {
            return;
        }
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30"]);
        let started = Instant::now();
        let result = output_within(command, "sleep", Duration::from_millis(300));
        assert!(matches!(result, Err(PublishError::Timeout(..))));
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
