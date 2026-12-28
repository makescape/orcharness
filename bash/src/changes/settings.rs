//! The settings of a repository, frozen while Git works on its files.
//!
//! They name programs that Git runs, a filter or a hook, on the host, and a task may have written
//! them. To check them and then run Git is not enough: a task can write them again and again, and
//! show harmless ones to the check alone. So Git does not go back to them. They are read once, what
//! names no program is written in a folder of ours, and `GIT_COMMON_DIR` leads Git to it: the rest
//! of the repository is there as links, while `HEAD` and the index stay where they are.

use super::git;
use crate::os;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder};
use std::io::{Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Not linked: the settings, and what leads to others or to programs.
const LEFT: [&str; 4] = ["config", "config.worktree", "commondir", "hooks"];
/// `git pack-refs` may make it meanwhile: linked even when it is not there.
const PACKED: &str = "packed-refs";

/// What makes a worktree partial, true or false.
const PARTIAL: [&str; 3] = [
    "core.sparsecheckout",
    "core.sparsecheckoutcone",
    "index.sparse",
];

/// Where these folders are made, in this process.
static PLACE: OnceLock<PathBuf> = OnceLock::new();

/// From now on they are made in `dir`, which no task writes. Not the system's temporary folder:
/// the sandboxes of some agents leave it open.
pub fn keep_in(dir: PathBuf) {
    let _ = PLACE.set(dir);
}

/// Those of one repository, for as long as this value lives.
pub struct Settings {
    dir: tempfile::TempDir,
    /// The repository's own folder, which its worktrees share.
    common: PathBuf,
    /// What of `PARTIAL` was set for the worktree that was read alone.
    worktree: Vec<u8>,
    /// `-c`: the hooks that the user's own settings declare.
    off: Vec<String>,
}

struct Entry<'a> {
    /// The user's, for all their repositories.
    user: bool,
    worktree: bool,
    key: Cow<'a, str>,
    /// None: a key without `=`, which is true.
    value: Option<&'a [u8]>,
}

impl Entry<'_> {
    /// The name of a filter and its key.
    fn filter(&self) -> Option<(&str, &str)> {
        self.key.strip_prefix("filter.")?.rsplit_once('.')
    }

    /// Git uses it on files, and it names no program. This lists what stays, not what goes: a
    /// setting to come that names a program is not in it, nor is a secret (`http.extraheader`, the
    /// token of an address).
    fn harmless(&self) -> bool {
        let (section, rest) = self.key.split_once('.').unwrap_or((&self.key, ""));
        let name = rest.rsplit('.').next().unwrap_or_default();
        match section {
            "core" => ![
                "alternaterefscommand",
                "askpass",
                "editor",
                "fsmonitor",
                "gitproxy",
                "hookspath",
                "pager",
                "sshcommand",
            ]
            .contains(&name),
            "diff" => !["command", "external", "textconv"].contains(&name),
            // Those of the worktree are in ours already.
            "extensions" => name != "worktreeconfig",
            // git-lfs would run what the repository adds to it.
            "lfs" => {
                !rest.starts_with("extension.")
                    && !rest.starts_with("customtransfer.")
                    && name != "standalonetransferagent"
            }
            "remote" => name == "fetch",
            "apply" | "attr" | "branch" | "feature" | "index" | "sparse" | "status" | "user" => {
                true
            }
            _ => false,
        }
    }
}

/// `listed`: `[<scope> NUL] <key> [LF <value>] NUL`, the last value of a key being the one that
/// counts.
fn entries(listed: &[u8], scoped: bool) -> Vec<Entry<'_>> {
    let mut fields = listed
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    let mut entries = Vec::new();
    loop {
        let scope = if scoped { fields.next() } else { None };
        let Some(record) = fields.next() else {
            return entries;
        };
        let end = record.iter().position(|byte| *byte == b'\n');
        entries.push(Entry {
            user: scope.is_some_and(|scope| !matches!(scope, b"local" | b"worktree")),
            worktree: scope == Some(b"worktree"),
            key: String::from_utf8_lossy(&record[..end.unwrap_or(record.len())]),
            value: end.map(|end| &record[end + 1..]),
        });
    }
}

/// The file that Git gets, what it holds of the worktree alone, and the hooks to turn off.
fn sorted(listed: &[u8], scoped: bool) -> (Vec<u8>, Vec<u8>, Vec<String>) {
    let entries = entries(listed, scoped);
    // A filter goes as a whole: the user's of that name, if any, is the one that runs.
    let refused: BTreeSet<&str> = (entries.iter().filter(|entry| !entry.user))
        .filter_map(|entry| {
            let (name, kind) = entry.filter()?;
            let value = String::from_utf8_lossy(entry.value.unwrap_or_default());
            (kind != "required" && !known_filter(&value)).then_some(name)
        })
        .collect();
    let (mut config, mut worktree) = (Vec::new(), Vec::new());
    for entry in entries.iter().filter(|entry| !entry.user) {
        let stays = match entry.filter() {
            Some((name, _)) => !refused.contains(name),
            None => entry.harmless(),
        };
        if stays {
            write(&mut config, &entry.key, entry.value);
        }
        if entry.worktree && PARTIAL.contains(&&*entry.key) {
            let said = |value: &[u8]| value.to_ascii_lowercase();
            let yes = |value| matches!(&*said(value), b"true" | b"yes" | b"on" | b"1");
            let on = entry.value.is_none_or(yes);
            let value: &[u8] = if on { b"true" } else { b"false" };
            write(&mut worktree, &entry.key, Some(value));
        }
    }
    // Since Git 2.54 a setting declares a hook, which `core.hooksPath` does not turn off.
    let hooks: BTreeSet<&str> = (entries.iter().filter(|entry| entry.user || !scoped))
        .filter_map(|entry| entry.key.strip_prefix("hook.")?.strip_suffix(".command"))
        // `-c` ends the key at the first `=`.
        .filter(|name| !name.contains('='))
        .collect();
    let off = hooks
        .iter()
        .map(|name| format!("hook.{name}.enabled=false"));
    (config, worktree, off.collect())
}

/// A setting, as Git writes it in a file of them.
fn write(config: &mut Vec<u8>, key: &str, value: Option<&[u8]>) {
    let Some((section, rest)) = key.split_once('.') else {
        return;
    };
    let (sub, name) = match rest.rsplit_once('.') {
        Some((sub, name)) => {
            let sub = sub.replace('\\', "\\\\").replace('"', "\\\"");
            (format!(" \"{sub}\""), name)
        }
        None => (String::new(), rest),
    };
    config.extend_from_slice(format!("[{section}{sub}]\n\t{name}").as_bytes());
    if let Some(value) = value {
        config.extend_from_slice(b" = \"");
        for byte in value {
            match byte {
                b'\n' => config.extend_from_slice(b"\\n"),
                b'\t' => config.extend_from_slice(b"\\t"),
                8 => config.extend_from_slice(b"\\b"),
                b'"' | b'\\' => config.extend_from_slice(&[b'\\', *byte]),
                _ => config.push(*byte),
            }
        }
        config.push(b'"');
    }
    config.push(b'\n');
}

/// As their installers write it, found in the PATH: a path could lead into the folder.
fn known_filter(command: &str) -> bool {
    let mut words = command.split(' ').filter(|word| !word.is_empty());
    let program = words.next().unwrap_or_default().trim_matches('"');
    let arguments = ["clean", "smudge", "filter-process", "--", "%f", "--skip"];
    ["git-lfs", "git-crypt"].contains(&program) && words.all(|word| arguments.contains(&word))
}

impl Settings {
    /// A managed copy always uses raw local objects. No project, user or
    /// system configuration, attributes, filters or hooks are inherited.
    pub(crate) fn managed(common: &Path) -> std::io::Result<Self> {
        let dir = private_settings(b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n")?;
        for name in ["objects", "refs", PACKED, "worktrees"] {
            os::link(&common.join(name), &dir.path().join(name))?;
        }
        Ok(Self {
            dir,
            common: common.to_path_buf(),
            worktree: Vec::new(),
            off: Vec::new(),
        })
    }

    /// Git reads the exact bytes that were checked. No pipe writer can
    /// block while Git's output is being collected.
    pub(crate) fn input(&self, bytes: &[u8]) -> std::io::Result<std::process::Stdio> {
        let mut file = tempfile::tempfile_in(self.dir.path())?;
        file.write_all(bytes)?;
        file.rewind()?;
        Ok(file.into())
    }

    /// Those of the repository that holds `folder`.
    pub fn of(folder: &Path) -> Result<Self, String> {
        Self::read_with(folder, Command::output)
    }

    pub(super) fn read_with(
        folder: &Path,
        output: impl Fn(&mut Command) -> std::io::Result<std::process::Output>,
    ) -> Result<Self, String> {
        let unread = || "Git could not read its settings here".to_owned();
        let mut listed = None;
        // Before Git 2.26 nothing says whose a setting is: all are taken as the repository's.
        for scope in [Some("--show-scope"), None] {
            let output = output(git(folder).arg("config").args(scope).args(["-z", "--list"]))
                .map_err(|error| error.to_string())?;
            match output.status.code() {
                Some(0) => {
                    listed = Some((output.stdout, scope.is_some()));
                    break;
                }
                // An option that it does not know.
                Some(129) if scope.is_some() => {}
                _ => break,
            }
        }
        let (listed, scoped) = listed.ok_or_else(unread)?;
        let (config, worktree, off) = sorted(&listed, scoped);
        let common = output(git(folder).args(["rev-parse", "--git-common-dir"]))
            .map_err(|error| error.to_string())?;
        if !common.status.success() {
            return Err(unread());
        }
        let common = String::from_utf8(common.stdout).map_err(|error| error.to_string())?;
        let common = folder.join(common.trim_end_matches('\n'));
        let common = common.canonicalize().map_err(|error| error.to_string())?;
        let dir = linked(&config, &common).map_err(|error| format!("Git settings: {error}"))?;
        Ok(Self {
            dir,
            common,
            worktree,
            off,
        })
    }

    /// Git in `folder`, of the same repository, for what reads or writes its files: no program but
    /// the filters of the user's own settings, and git-lfs and git-crypt, by their name, which set
    /// themselves up in a repository. While `self` lives.
    pub fn git(&self, folder: &Path) -> Command {
        let mut command = git(folder);
        command.env("GIT_COMMON_DIR", self.dir.path());
        for hook in &self.off {
            command.args(["-c", hook]);
        }
        command
    }

    /// Git makes no worktree through a link to nothing.
    pub fn before_a_worktree(&self) -> std::io::Result<()> {
        let worktrees = self.common.join("worktrees");
        fs::create_dir_all(&worktrees)?;
        let link = self.dir.path().join("worktrees");
        match link.is_dir() {
            true => Ok(()),
            false => os::link(&worktrees, &link),
        }
    }

    /// The worktree `root` that Git made with these settings, given back to the repository. Before
    /// 2.48 Git writes our folder in its `.git`. It is as partial as the one it comes from: Git
    /// would copy there all the settings of that one, which ours do not announce.
    ///
    /// A task may write in the repository, and put links where this writes. It gets nothing
    /// written elsewhere: neither words of its own, nor over a file that is there.
    pub fn adopt(&self, root: &Path) -> std::io::Result<()> {
        let link = root.join(".git");
        let before = fs::symlink_metadata(&link)?;
        if !before.is_file() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let text = fs::read_to_string(&link)?;
        let name = text.trim_end().strip_prefix("gitdir: ").map(Path::new);
        let name = name.and_then(Path::file_name);
        let own = self.common.join("worktrees");
        let own = own.join(name.ok_or(std::io::ErrorKind::InvalidData)?);
        if !self.worktree.is_empty() {
            let mut file = tempfile::NamedTempFile::new_in(&own)?;
            file.write_all(&self.worktree)?;
            file.persist_noclobber(own.join("config.worktree"))?;
        }
        let own = own.to_str().ok_or(std::io::ErrorKind::InvalidData)?;
        let right = format!("gitdir: {own}\n");
        if text != right {
            // The name is taken, never followed.
            let mut file = tempfile::NamedTempFile::new_in(root)?;
            file.write_all(right.as_bytes())?;
            file.as_file().set_permissions(before.permissions())?;
            file.persist(link)?;
        }
        Ok(())
    }
}

fn private_settings(config: &[u8]) -> std::io::Result<tempfile::TempDir> {
    let place = match PLACE.get() {
        // The tests share a process, and one of them removes the folder it named.
        _ if cfg!(test) => std::env::temp_dir(),
        Some(place) => place.clone(),
        None => return Err(std::io::Error::other("they have no folder of their own")),
    };
    os::private_dir(DirBuilder::new().recursive(true)).create(&place)?;
    let dir = tempfile::Builder::new()
        .prefix("settings-")
        .tempdir_in(place)?;
    os::set_private_dir(dir.path())?;
    fs::write(dir.path().join("config"), config)?;
    Ok(dir)
}

/// What Git takes for the folder `common`: `config`, and links to all the rest.
fn linked(config: &[u8], common: &Path) -> std::io::Result<tempfile::TempDir> {
    let dir = private_settings(config)?;
    // A list cut short would make another repository of it.
    let names = fs::read_dir(common)?.map(|entry| Ok(entry?.file_name()));
    let mut names = names.collect::<std::io::Result<Vec<_>>>()?;
    names.retain(|name| !name.eq_ignore_ascii_case(PACKED));
    names.push(PACKED.into());
    for name in names {
        if !(LEFT.iter()).any(|left| name.eq_ignore_ascii_case(left)) {
            os::link(&common.join(&name), &dir.path().join(&name))?;
        }
    }
    Ok(dir)
}

#[cfg(test)]
mod tests;
