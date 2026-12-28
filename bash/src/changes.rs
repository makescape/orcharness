//! Read-only Git diffs for in-place Bash sessions and detached worktrees.

use orcharness_rpc::changes::{Changes, ChangesState, DiffLine, FileChange};
use orcharness_rpc::variant_fork::{KeptCopy, KeptCopyCode};
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

mod base;
pub(crate) mod observation;
pub mod settings;

pub use base::Start;
use settings::Settings;

const MAX_PATCH: usize = 1 << 20;
/// The patches of all the files, read at once.
const MOST_PATCHES: usize = 16 << 20;
/// Submodules are compared by their commit, never entered: Git would run there what their settings
/// name, which a task writes, out of its sandbox.
const SHALLOW: &str = "--ignore-submodules=dirty";
/// Lines kept for the whole diff, as the Kernel's `MAX_LINES`.
pub(crate) const MAX_LINES: usize = 20_000;
/// Files that the reason of a worktree that stays names.
const FEW: usize = 5;
/// Those that its answer lists, as the Kernel's.
const LISTED: usize = 100;
/// Folders that a package manager or a build fills again, at any depth: ignored, they keep no
/// worktree. The Kernel's `GENERATED_FOLDERS`.
const MADE_AGAIN: [&str; 11] = [
    "node_modules",
    ".pnpm-store",
    ".venv",
    "venv",
    "target",
    "dist",
    "build",
    ".next",
    ".turbo",
    "__pycache__",
    ".cache",
];

/// Git in `folder`, on the host, for what does not look at its files (`Settings::git` does). It
/// fetches nothing: a repository may say that an object is elsewhere and name the program that
/// brings it. Git knows `GIT_NO_LAZY_FETCH` since 2.45; the other word is enough before.
pub fn git(folder: &Path) -> Command {
    let mut command = crate::native::command("git");
    command
        .current_dir(folder)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ]);
    command
}

pub fn head(folder: &Path) -> Result<Option<String>, String> {
    let output = git(folder)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .map_err(|error| error.to_string())?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()))
}

fn root(folder: &Path) -> Result<PathBuf, String> {
    let output = git(folder)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("Bash worktree placement needs a Git repository".into());
    }
    let root = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    Ok(root.trim_end_matches('\n').into())
}

/// Removes what `worktree` had made for the session `id` when its daemon died, if anything.
pub fn forget_worktree(folder: &Path, id: &str) -> Result<(), String> {
    let Ok(root) = root(folder) else {
        return Ok(());
    };
    let name = format!("bash-{id}");
    let destination = beside(&root)?.join(&name);
    discard(&root, &destination, name.as_ref())
}

/// The worktree of the session `id` and the commit it is at. `given_up`: Git ends there.
pub fn worktree(
    folder: &Path,
    id: &str,
    given_up: &AtomicBool,
) -> Result<(PathBuf, String), String> {
    let root = &root(folder)?;
    let base = head(root)?.ok_or("Bash worktree placement needs an initial commit")?;
    let destination = beside(root)?.join(format!("bash-{id}"));
    add(root, &destination, &base, Some(given_up))?;
    Ok((destination, base))
}

/// The folder of the worktrees of the repository at `root`, beside it: the one that holds `root`
/// when that is a session's worktree itself.
pub fn beside(root: &Path) -> Result<PathBuf, String> {
    let mine = root
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("bash-"));
    let siblings = match root.parent().filter(|dir| mine && holds_worktrees(dir)) {
        Some(siblings) => siblings.to_path_buf(),
        None => {
            let mut siblings = root.as_os_str().to_os_string();
            siblings.push(".worktrees");
            siblings.into()
        }
    };
    std::fs::create_dir_all(&siblings).map_err(|error| error.to_string())?;
    if !siblings.symlink_metadata().is_ok_and(|info| info.is_dir()) {
        return Err("Bash worktrees require a regular sibling directory".into());
    }
    Ok(siblings)
}

fn holds_worktrees(dir: &Path) -> bool {
    dir.to_string_lossy().ends_with(".worktrees")
}

/// A worktree of the repository at `root`, on no branch, at the commit `base`. Git ends once
/// `given_up`, and what it had made is for the caller to remove.
pub fn add(
    root: &Path,
    destination: &Path,
    base: &str,
    given_up: Option<&AtomicBool>,
) -> Result<(), String> {
    let settings = Settings::of(root)?;
    (settings.before_a_worktree()).map_err(|error| error.to_string())?;
    let mut git = settings
        .git(root)
        .args(["worktree", "add", "--detach", "--quiet"])
        .arg(destination)
        .arg(base)
        .stdout(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    loop {
        if let Some(status) = git.try_wait().map_err(|error| error.to_string())? {
            if !status.success() {
                return Err("Git could not create the detached Bash worktree".into());
            }
            return (settings.adopt(destination)).map_err(|error| error.to_string());
        }
        if given_up.is_some_and(|given_up| given_up.load(Ordering::Acquire)) {
            // With the programs it runs: it leads its own group.
            crate::os::kill_group(git.id());
            git.wait().map_err(|error| error.to_string())?;
            return Err("The worktree was given up".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Why a worktree of ours stays with its session gone, and the files that keep it: their names
/// alone, never what they hold.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    pub code: KeptCopyCode,
    pub reason: String,
    pub files: Vec<String>,
}

impl Held {
    pub fn files(reason: String, mut files: Vec<String>) -> Self {
        files.truncate(LISTED);
        Self {
            code: KeptCopyCode::Files,
            reason,
            files,
        }
    }

    pub fn unknown(reason: String) -> Self {
        Self {
            code: KeptCopyCode::Unknown,
            reason,
            files: Vec::new(),
        }
    }

    /// The contract's own form, for the worktree at `root`.
    pub fn at(&self, root: &Path) -> KeptCopy {
        KeptCopy {
            path: root.display().to_string(),
            code: self.code,
            reason: self.reason.clone(),
            files: self.files.clone(),
        }
    }
}

/// `a, b and 3 more`.
pub fn few(names: &[String]) -> String {
    let more = names.len().saturating_sub(FEW);
    let more = (more > 0).then(|| format!(" and {more} more"));
    names[..names.len().min(FEW)].join(", ") + &more.unwrap_or_default()
}

/// The files of a checkout that no commit holds, by their path in it.
#[derive(Default)]
pub struct Loose {
    /// Changed since the last commit, or that Git does not know.
    pub changed: Vec<String>,
    /// Submodules with anything in their folder. It is not looked into: a task may have written
    /// the settings of a repository there, which name programs that Git would run on the host.
    pub submodules: Vec<String>,
    /// Those that Git ignores, less what is made again (`MADE_AGAIN`).
    pub ignored: Vec<String>,
}

impl Loose {
    /// Of the checkout whose root is `root`.
    pub fn of(root: &Path) -> Result<Self, String> {
        let settings = Settings::of(root)?;
        let listed = |args: &[&str]| {
            let output = settings.git(root).args(args).output();
            let output = output.map_err(|error| error.to_string())?;
            let done = output.status.success().then_some(output.stdout);
            let done = done.ok_or("Git cannot tell what it holds")?;
            let rows = done.split(|byte| *byte == 0).filter(|row| !row.is_empty());
            let rows = rows.map(|row| String::from_utf8_lossy(row).into_owned());
            Ok::<Vec<String>, String>(rows.collect())
        };
        let mut found = Self::default();
        for row in listed(&[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--ignored=matching",
            SHALLOW,
        ])? {
            let Some((state, path)) = row.split_at_checked(3) else {
                continue;
            };
            if state != "!! " {
                found.changed.push(path.to_owned());
                continue;
            }
            let mut parts = path.split('/');
            if !parts.any(|name| MADE_AGAIN.contains(&name) || name == ".DS_Store") {
                found.ignored.push(path.to_owned());
            }
        }
        for row in listed(&["ls-files", "--stage", "-z"])? {
            if let Some((entry, path)) = row.split_once('\t')
                && entry.starts_with("160000 ")
                && !std::fs::read_dir(root.join(path)).is_ok_and(|mut dir| dir.next().is_none())
                && root.join(path).symlink_metadata().is_ok()
            {
                found.submodules.push(format!("{path}/"));
            }
        }
        found.changed.retain(|path| {
            let path = path.trim_end_matches('/');
            !(found.submodules.iter()).any(|known| known.trim_end_matches('/') == path)
        });
        Ok(found)
    }
}

/// The work that only the worktree at `root` holds, if any. A state Git cannot tell counts as work.
fn unfinished(root: &Path) -> Option<Held> {
    let loose = match Loose::of(root) {
        Ok(loose) => loose,
        Err(why) => return Some(Held::unknown(why)),
    };
    let mut reasons = Vec::new();
    for (what, names) in [
        ("uncommitted files", &loose.changed),
        ("submodules with files of their own", &loose.submodules),
        ("files that Git ignores", &loose.ignored),
    ] {
        if !names.is_empty() {
            reasons.push(format!("{what}: {}", few(names)));
        }
    }
    let refs = ["--not", "--branches", "--remotes", "--tags"];
    let ahead = [&["rev-list", "--max-count=1", "HEAD"], &refs[..]].concat();
    let ahead = git(root).args(ahead).output();
    let on_a_branch = ahead.is_ok_and(|output| output.status.success() && output.stdout.is_empty());
    if !on_a_branch {
        reasons.push("commits that are on no branch".into());
    }
    if reasons.is_empty() {
        return None;
    }
    let reason = format!("it has {}", reasons.join("; "));
    let files = [loose.changed, loose.submodules, loose.ignored].concat();
    Some(match files.is_empty() {
        true => Held {
            code: KeptCopyCode::Commits,
            reason,
            files,
        },
        false => Held::files(reason, files),
    })
}

/// Removes the worktree that `worktree` made for the session `id`, and nothing else: a record
/// that names another folder is refused. The project, its branches and its commits stay. One
/// that holds unfinished work stays too, unless the user gave it up (`whatever`): why it stays.
pub fn remove_worktree(
    project: &Path,
    folder: &Path,
    id: &OsStr,
    whatever: bool,
) -> Result<Option<Held>, String> {
    let mut name = OsString::from("bash-");
    name.push(id);
    let siblings = made(project, folder, &name)?;
    if folder.is_dir()
        && !whatever
        && let Some(why) = unfinished(folder)
    {
        return Ok(Some(why));
    }
    remove(project, folder, siblings)?;
    Ok(None)
}

/// Removes the worktree that Bash made under `name`, whatever it holds.
pub fn discard(project: &Path, folder: &Path, name: &OsStr) -> Result<(), String> {
    remove(project, folder, made(project, folder, name)?)
}

/// The folder that holds `folder`, if that is the worktree that Bash made under `name`.
fn made<'f>(project: &Path, folder: &'f Path, name: &OsStr) -> Result<&'f Path, String> {
    let siblings = folder.parent().filter(|dir| {
        folder.file_name() == Some(name) && holds_worktrees(dir) && !project.starts_with(folder)
    });
    siblings.ok_or_else(|| "this folder is not a Bash worktree".into())
}

fn remove(project: &Path, folder: &Path, siblings: &Path) -> Result<(), String> {
    let known = project.is_dir();
    // Twice: a stop while Git made it leaves it locked. Refused when Git does not know the folder,
    // or finds it half made.
    let forget = || {
        let mut remove = git(project);
        remove.args(["worktree", "remove", "--force", "--force"]);
        let output = remove.arg(folder).output();
        output.is_ok_and(|output| output.status.success())
    };
    let forgotten = known && forget();
    crate::daemon::remove_dir(folder)?;
    if known {
        // The folder gone, nothing is left to find in it.
        if !forgotten {
            forget();
        }
        let _ = git(project).args(["worktree", "prune"]).output();
    }
    // Only once empty.
    let _ = std::fs::remove_dir(siblings);
    Ok(())
}

fn empty(folder: &Path) -> Changes {
    Changes {
        state: ChangesState::Ready,
        repo: folder.display().to_string(),
        base: String::new(),
        checkpoint: None,
        applied: None,
        apply_recovery: None,
        files: Vec::new(),
        truncated: false,
        roots: None,
    }
}

/// Those of a session that is being made.
pub fn starting() -> Result<Value, String> {
    let changes = Changes {
        state: ChangesState::Starting,
        ..empty(Path::new(""))
    };
    serde_json::to_value(changes).map_err(|error| error.to_string())
}

/// A folder without a repository: nothing to compare.
pub fn none(folder: &Path) -> Result<Value, String> {
    serde_json::to_value(empty(folder)).map_err(|error| error.to_string())
}

/// Every folder around `folder` is known to lack a repository. A `.git` file can name a worktree,
/// and metadata that cannot be read must still report an error.
fn in_no_repository(folder: &Path) -> bool {
    folder.ancestors().all(|dir| {
        matches!(dir.join(".git").symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    })
}

/// Names only, relative to this session. A rule can be removed during a turn.
/// Remember what was already there without opening any ignored file. A whole
/// ignored directory needs only one name, regardless of its contents.
pub(crate) fn turn_paths(
    folder: &Path,
    before: bool,
    observation: &observation::Observation,
) -> Option<(Vec<u8>, Vec<u8>)> {
    if in_no_repository(folder) {
        return None;
    }
    let settings = Settings::read_with(folder, |git| observation.output(git, MAX_PATCH)).ok()?;
    let list = |options: &[&str], limit| {
        let mut git = settings.git(folder);
        git.args([
            "-c",
            "submodule.recurse=false",
            "ls-files",
            "-z",
            "--others",
            "--exclude-standard",
        ]);
        let output = observation
            .output(git.args(options).arg("--"), limit)
            .ok()?;
        let names = output.stdout;
        (output.status.success() && (names.is_empty() || names.last() == Some(&0))).then_some(names)
    };
    let paths = list(&["--cached"], MAX_PATCH)?;
    let ignored = if before {
        list(&["--ignored", "--directory"], MAX_PATCH - paths.len())?
    } else {
        Vec::new()
    };
    Some((paths, ignored))
}

/// What changed in `folder` since `start`: committed or not, tracked or not. Without a start, a
/// session older than it, only what the last commit does not hold. The paths are those of
/// `folder`, which the answer names (`repo`), and nothing around it is told: it may be one of the
/// folders of its repository.
pub fn read(folder: &Path, start: Option<&Start>) -> Result<Value, String> {
    let mut result = empty(folder);
    if !folder.is_dir() {
        result.state = ChangesState::FolderMissing;
        return serde_json::to_value(result).map_err(|error| error.to_string());
    }
    // Folder mode also accepts ordinary directories.
    if in_no_repository(folder) {
        return none(folder);
    }
    if let Some(head) = head(folder)? {
        let base = start.map(|start| start.base(folder, &head));
        (result.base, result.truncated) = match base {
            Some(base) => (base.commit, base.partial),
            None => (head, false),
        };
    }
    let against = match result.base.is_empty() {
        false => result.base.clone(),
        true => no_files(folder)?,
    };
    let settings = Settings::of(folder)?;
    let differ = |form: &[&str]| {
        let mut diff = settings.git(folder);
        diff.args(["diff", "--no-ext-diff", "--no-textconv", "--no-color"]);
        // Even with `diff.submodule=diff`, never ask Git to open the nested repository.
        diff.args(["--no-renames", "--relative", SHALLOW, "--submodule=short"]);
        diff.args(["--src-prefix=a/", "--dst-prefix=b/"]);
        diff.args(form);
        diff
    };
    let (tracked, clipped) = capture(
        differ(&["--find-renames", "--name-status", "-z"]).args([&against, "--"]),
        MAX_PATCH,
        false,
    )?;
    result.truncated |= clipped;
    let others = ["ls-files", "--others", "--exclude-standard", "-z"];
    let (untracked, clipped) = capture(git(folder).args(others), MAX_PATCH, false)?;
    result.truncated |= clipped;
    let others = untracked
        .split_inclusive(|byte| *byte == 0)
        .filter_map(|path| path.strip_suffix(b"\0"))
        .map(|path| Name {
            status: b'?',
            old: None,
            path,
        });
    let mut patches = patches(
        differ(&["--find-renames", "--patch-with-raw", "-z"]).args([&against, "--"]),
        &mut result.truncated,
    )?;
    let mut remaining = MAX_LINES;
    for name in names(&tracked).chain(others) {
        let status = name.status;
        let (Ok(path), Ok(old)) = (
            std::str::from_utf8(name.path),
            name.old.map(std::str::from_utf8).transpose(),
        ) else {
            result.truncated = true;
            continue;
        };
        if !visible(path, old.is_some())
            || old.is_some_and(|old| !visible(old, true) || old == path)
        {
            continue;
        }
        let mut file = FileChange {
            path: path.into(),
            old_path: old.map(str::to_string),
            status: match status {
                b'A' | b'?' => "A",
                b'D' => "D",
                b'R' => "R",
                _ => "M",
            }
            .into(),
            add: 0,
            del: 0,
            binary: false,
            lines: Vec::new(),
        };
        // A repository of its own is one line.
        if remaining > 0 && !path.ends_with('/') {
            let bytes = match patches
                .remove(name.path)
                .filter(|(source, _)| status != b'?' && source.as_deref() == name.old)
            {
                Some((_, patch)) => patch,
                // A new name on its own would give the entire file as an addition.
                // Never combine a rename and a patch for a different pair of names.
                None if old.is_some() => {
                    result.truncated = true;
                    continue;
                }
                None => {
                    let (mut patch, untracked) = (differ(&[]), status == b'?');
                    match untracked {
                        true => patch.args(["--no-index", "--", "/dev/null", path]),
                        false => patch.args([&against, "--", path]),
                    };
                    let (bytes, clipped) = capture(&mut patch, MAX_PATCH, untracked)?;
                    result.truncated |= clipped;
                    bytes
                }
            };
            if let Ok(patch) = std::str::from_utf8(&bytes) {
                parse_patch(&mut file, patch, &mut remaining, &mut result.truncated);
            } else {
                // Never attach replacement characters to a line of the source.
                file.binary = true;
                result.truncated = true;
            }
        } else if remaining == 0 {
            result.truncated = true;
        }
        result.files.push(file);
        if result.files.len() == 500 {
            result.truncated = true;
            break;
        }
    }
    serde_json::to_value(result).map_err(|error| error.to_string())
}

/// The lines between two kept versions of one file, which are in no repository; `before`: `None`
/// when the file is new. They differ: no line is an error, not an answer.
pub(crate) fn pair(
    before: Option<&Path>,
    after: &Path,
    file: &mut FileChange,
    remaining: &mut usize,
    truncated: &mut bool,
) -> Result<(), String> {
    let folder = after.parent().ok_or("a kept file has a folder")?;
    let mut diff = git(folder);
    diff.args(["-c", "core.attributesFile=", "diff", "--no-index"]);
    diff.args(["--no-ext-diff", "--no-textconv"]);
    diff.args(["--no-color", "--no-renames", "--no-prefix", "--"]);
    diff.arg(before.unwrap_or(Path::new("/dev/null")))
        .arg(after);
    let (bytes, clipped) = capture(&mut diff, MAX_PATCH, true)?;
    if bytes.is_empty() {
        return Err("Git could not compare two versions of a file".into());
    }
    *truncated |= clipped;
    match std::str::from_utf8(&bytes) {
        Ok(patch) => parse_patch(file, patch, remaining, truncated),
        Err(_) => (file.binary, *truncated) = (true, true),
    }
    Ok(())
}

/// The empty tree, which Git knows in every repository.
fn no_files(root: &Path) -> Result<String, String> {
    let output = git(root)
        .args(["hash-object", "-t", "tree", "--stdin"])
        .output()
        .map_err(|error| error.to_string())?;
    let id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    match output.status.success() && !id.is_empty() {
        true => Ok(id),
        false => Err("Git could not read Bash changes".into()),
    }
}

/// Both sides must be ordinary names below this folder. A final slash marks
/// an opaque, untracked repository and does not authorize a read inside it.
fn visible(path: &str, renamed: bool) -> bool {
    // Git terminates single names with NUL. Keep the stricter rule for both
    // ends of a rename, where the old path can become a review anchor.
    !path
        .chars()
        .any(|c| c.is_control() && (renamed || !matches!(c, '\n' | '\r' | '\t')))
        && path
            .strip_suffix('/')
            .unwrap_or(path)
            .split('/')
            .all(|part| {
                let lower = part.to_ascii_lowercase();
                !matches!(
                    lower.as_str(),
                    "" | "."
                        | ".."
                        | ".git"
                        | ".orcharness-attachments"
                        | ".termorcharness-attachments"
                        | ".ssh"
                        | ".aws"
                        | ".gnupg"
                        | ".env"
                ) && !lower.starts_with(".env.")
            })
}

struct Name<'a> {
    status: u8,
    old: Option<&'a [u8]>,
    path: &'a [u8],
}

/// In both --name-status and --raw, a rename has two complete NUL-terminated
/// names. The last name of a list cut short is never usable.
fn names(bytes: &[u8]) -> impl Iterator<Item = Name<'_>> {
    let mut fields = bytes
        .split_inclusive(|byte| *byte == 0)
        .filter_map(|field| field.strip_suffix(b"\0"));
    std::iter::from_fn(move || {
        let status = *fields.next()?.rsplit(|b| *b == b' ').next()?.first()?;
        let old = if status == b'R' {
            Some(fields.next()?)
        } else {
            None
        };
        Some(Name {
            status,
            old,
            path: fields.next()?,
        })
    })
}

type Patches = HashMap<Vec<u8>, (Option<Vec<u8>>, Vec<u8>)>;

/// The names used to match a patch come from the same Git command. Patch
/// headers alone are ambiguous for quoted paths and names containing " b/".
fn patches(diff: &mut Command, truncated: &mut bool) -> Result<Patches, String> {
    let (bytes, clipped) = capture(diff, MOST_PATCHES, false)?;
    let Some(end) = bytes.windows(2).position(|pair| pair == [0, 0]) else {
        return Ok(HashMap::new());
    };
    let patch = &bytes[end + 2..];
    let mut offset = 0;
    let mut starts = patch
        .split_inclusive(|b| *b == b'\n')
        .filter_map(|line| {
            let at = offset;
            offset += line.len();
            line.starts_with(b"diff ").then_some(at)
        })
        .peekable();
    let mut result = HashMap::new();
    for name in names(&bytes[..=end]) {
        let Some(start) = starts.next() else {
            if clipped {
                break;
            }
            return Ok(HashMap::new());
        };
        // Changing a regular file into a symlink produces two patches.
        if name.status == b'T' && starts.next().is_none() {
            if clipped {
                break;
            }
            return Ok(HashMap::new());
        }
        let end = starts.peek().copied().unwrap_or(patch.len());
        if end < patch.len() || !clipped {
            let length = end - start;
            if length > MAX_PATCH {
                if name.old.is_none() {
                    continue;
                }
                *truncated = true;
            }
            result.insert(
                name.path.to_vec(),
                (
                    name.old.map(<[u8]>::to_vec),
                    patch[start..start + length.min(MAX_PATCH)].to_vec(),
                ),
            );
        }
    }
    if starts.next().is_some() {
        return Ok(HashMap::new());
    }
    Ok(result)
}

fn capture(
    command: &mut Command,
    limit: usize,
    allow_difference: bool,
) -> Result<(Vec<u8>, bool), String> {
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .expect("piped output")
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    let status = child.wait().map_err(|error| error.to_string())?;
    let clipped = bytes.len() > limit;
    bytes.truncate(limit);
    if !clipped && !status.success() && !(allow_difference && status.code() == Some(1)) {
        return Err("Git could not read Bash changes".into());
    }
    Ok((bytes, clipped))
}

fn parse_patch(file: &mut FileChange, patch: &str, remaining: &mut usize, truncated: &mut bool) {
    let mut hunk = None;
    for line in patch.lines() {
        if line.starts_with("Binary files ") {
            file.binary = true;
        }
        // A file that became a link has two: the names of the second are no lines of the first.
        if line.starts_with("diff ") {
            hunk = None;
        }
        if let Some(header) = line.strip_prefix("@@ ") {
            let mut ranges = header.split_whitespace();
            let start = |range: &str| range.get(1..)?.split(',').next()?.parse::<u32>().ok();
            hunk = ranges
                .next()
                .and_then(start)
                .zip(ranges.next().and_then(start));
        } else if let Some((a, b)) = &mut hunk
            && let Some(kind) = line.as_bytes().first()
        {
            let (left, right) = match kind {
                b'+' => {
                    file.add += 1;
                    *b += 1;
                    (None, Some(*b - 1))
                }
                b'-' => {
                    file.del += 1;
                    *a += 1;
                    (Some(*a - 1), None)
                }
                b' ' => {
                    *a += 1;
                    *b += 1;
                    (Some(*a - 1), Some(*b - 1))
                }
                _ => continue,
            };
            if *remaining == 0 {
                *truncated = true;
                continue;
            }
            *remaining -= 1;
            file.lines.push(DiffLine {
                a: left,
                b: right,
                kind: (*kind as char).to_string(),
                text: line[1..].into(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn dev_ins_88_incomplete_names_or_private_paths_cannot_be_used() {
        assert_eq!(names(b"R100\0first\0last").count(), 0);
        assert_eq!(names(b"R100\0first\0").count(), 0);
        let listed = names(b"M\0a\0R099\0b\0c\0D\0d\0").collect::<Vec<_>>();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[1].old, Some(b"b".as_slice()));
        assert_eq!(listed[1].path, b"c");
        assert_eq!(listed[2].path, b"d");
        for name in [
            ".env",
            ".ENV.local",
            ".git/config",
            ".ssh/key",
            ".orcharness-attachments/lot/image",
            "../file",
            "/outside",
            "bad\nname",
        ] {
            assert!(!visible(name, true));
        }
        assert!(visible("lib b/dépôt à part/", false));
    }

    #[cfg(unix)]
    #[test]
    fn dev_ins_257_single_names_are_delimited_by_nul() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let init = git(root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(init.success());
        let path = "test\nretour\rligne\t2.txt";
        for file in [path, ".env.test\n1", "a\u{1b}b"] {
            fs::write(root.join(file), "ok\n").unwrap();
        }
        let changes = read(root, None).unwrap();
        assert_eq!(changes["files"].as_array().unwrap().len(), 1);
        assert_eq!(changes["files"][0]["path"], path);
        assert_eq!(changes["files"][0]["add"], 1);
    }

    #[test]
    fn dev_ins_88_only_git_can_pair_a_tracked_rename() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let run = |args: &[&str]| {
            let output = git(root)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["-c", "user.name=Test", "-c", "user.email=t@example.invalid"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
        };
        run(&["init", "-q"]);
        let old = "calculs b/été \"A\".py";
        let new = "tarifs printemps.py";
        let text = (1..=81).map(|i| format!("line {i}\n")).collect::<String>();
        fs::create_dir(root.join("calculs b")).unwrap();
        fs::write(root.join(old), &text).unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-qm", "base"]);
        fs::remove_file(root.join(old)).unwrap();
        fs::write(root.join(new), text.replace("line 3\n", "new line\n")).unwrap();
        let separate = read(root, None).unwrap();
        let files = separate["files"].as_array().unwrap();
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|f| f.get("oldPath").is_none()));
        run(&["add", "-A"]);
        let paired = read(root, None).unwrap();
        let files = paired["files"].as_array().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["path"], new);
        assert_eq!(files[0]["oldPath"], old);
        assert_eq!(files[0]["status"], "R");
        assert_eq!(files[0]["add"], 1);
        assert_eq!(files[0]["del"], 1);
        assert_eq!(files[0]["lines"][2]["a"], 3);
    }

    #[test]
    fn a_nested_repository_is_a_single_entry_even_when_git_would_show_its_files() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let run = |cwd: &Path, args: &[&str]| {
            let output = git(cwd)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["-c", "user.name=Test", "-c", "user.email=t@example.invalid"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
        };
        run(root, &["init", "-q"]);
        let tracked = root.join("module");
        let untracked = root.join("lib b/dépôt à part");
        for dir in [&tracked, &untracked] {
            fs::create_dir_all(dir).unwrap();
            run(dir, &["init", "-q"]);
            fs::write(dir.join("inside.txt"), "first\n").unwrap();
            run(dir, &["add", "."]);
            run(dir, &["commit", "-qm", "first"]);
        }
        run(root, &["add", "module"]);
        run(root, &["commit", "-qm", "gitlink"]);
        fs::write(tracked.join("inside.txt"), "second\n").unwrap();
        run(&tracked, &["commit", "-qam", "second"]);
        for setting in ["short", "log", "diff"] {
            run(root, &["config", "diff.submodule", setting]);
            let changes = read(root, None).unwrap();
            let files = changes["files"].as_array().unwrap();
            assert_eq!(files.len(), 2, "{setting}: {files:?}");
            assert_eq!(files[0]["path"], "module");
            let lines = files[0]["lines"].as_array().unwrap();
            assert_eq!(lines.len(), 2, "{setting}: {lines:?}");
            for line in lines {
                let text = line["text"].as_str().unwrap();
                assert!(text.starts_with("Subproject commit "));
            }
            assert_eq!(files[1]["path"], "lib b/dépôt à part/");
            assert_eq!(files[1]["lines"], serde_json::json!([]));
            assert!(!changes.to_string().contains("inside.txt"));
        }
    }

    #[test]
    fn only_a_worktree_made_for_the_session_is_removed() {
        let base = std::env::temp_dir().join(format!("ob-remove-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let project = base.join("project");
        let theirs = base.join("project.worktrees/bash-other");
        let elsewhere = base.join("documents/bash-mine");
        for dir in [&project, &theirs, &elsewhere] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for folder in [&project, &theirs, &elsewhere] {
            assert!(remove_worktree(&project, folder, "mine".as_ref(), true).is_err());
            assert!(folder.is_dir());
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_plain_folder_has_no_diff_but_a_broken_repository_still_fails() {
        let root = std::env::temp_dir().join(crate::os::uuid().unwrap());
        fs::create_dir(&root).unwrap();
        let folder = root.join("project");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("file.txt"), "first line\n").unwrap();
        assert_eq!(read(&folder, None).unwrap(), none(&folder).unwrap());

        // A linked worktree has a .git file, not a directory.
        let metadata = root.join("metadata");
        let init = git(&folder)
            .args(["init", "--quiet", "--separate-git-dir"])
            .arg(&metadata)
            .status()
            .unwrap();
        assert!(init.success());
        assert!(folder.join(".git").is_file());
        assert_eq!(read(&folder, None).unwrap()["files"][0]["path"], "file.txt");
        let nested = folder.join("nested");
        fs::create_dir(&nested).unwrap();
        assert!(
            git(&folder)
                .args(["add", "file.txt"])
                .status()
                .unwrap()
                .success()
        );
        fs::write(nested.join("inner.txt"), "first line\n").unwrap();
        assert_eq!(
            read(&nested, None).unwrap()["files"][0]["path"],
            "inner.txt"
        );
        fs::write(folder.join(".git"), "gitdir: missing\n").unwrap();
        assert!(read(&folder, None).is_err());
        assert!(read(&nested, None).is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
