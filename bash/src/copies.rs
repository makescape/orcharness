//! Copies of the repository, for the sub-agents of `delegate` that write apart (`worktree`): each
//! a Git worktree beside the repository, as a session's own (`changes::worktree`), at the state
//! the run's folder had when it called them, its uncommitted work included. What changed in one
//! comes back as a patch that the main agent applies, or not.
//!
//! The daemon gives the runs of a session the same folder (`--copies`), readable in the sandbox
//! and never written there. Each copy has a record in it, made before the copy: one that a crash
//! left behind is found again by it, told to the main agent at its next turn, and removed with the
//! session. A copy whose work the session's folder does not hold stays.
//!
//! Git runs here on the host, on files that a task wrote: never with the settings of a repository
//! that a task made ([`Base::of`]), nor inside one that lies in the folder ([`tree`]).

use crate::changes::settings::Settings;
use crate::changes::{self, Held, git};
use crate::guards::{self, Guards};
use crate::sandbox::quote;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The uncommitted files of a folder that Git keeps for its copies, at most.
const MOST_CHANGED: u64 = 512 << 20;
/// A patch that the main agent gets, at most.
const MOST_PATCH: u64 = 64 << 20;
/// The files a patch changes that its notice names.
const NAMED: usize = 30;
/// Whose is the commit that holds a folder's uncommitted work: on no branch, seen by nobody, and
/// never signed with the user's key.
const AUTHOR: [&str; 6] = [
    "-c",
    "commit.gpgSign=false",
    "-c",
    "user.name=Orcharness Bash",
    "-c",
    "user.email=bash@orcharness.invalid",
];

/// What the copies of one call start from.
pub struct Base {
    root: PathBuf,
    /// The run's folder in the repository.
    prefix: PathBuf,
    commit: String,
}

/// One copy, by its record.
#[derive(Clone)]
pub struct Copy {
    /// The repository it is a worktree of.
    project: PathBuf,
    root: PathBuf,
    /// Where its sub-agent works: the run's folder, in the copy.
    pub folder: PathBuf,
    base: String,
    record: PathBuf,
    /// The main agent has read what it holds.
    told: bool,
}

/// What a sub-agent did in its copy.
pub struct Changed {
    /// `M src/a.rs`, as Git names them.
    pub files: Vec<String>,
    /// Private files and repositories, which no patch carries.
    left_out: Vec<String>,
    /// Too large to be handed over.
    too_large: bool,
}

/// What Git prints, given `input`; else why it failed, in its words.
fn output(command: &mut Command, input: &[u8]) -> Result<Vec<u8>, String> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Git: {error}"))?;
    let mut pipe = child.stdin.take().expect("piped input");
    let ended = std::thread::scope(|scope| {
        // Git may answer before it has read everything. One that reads nothing says why.
        scope.spawn(move || pipe.write_all(input));
        child.wait_with_output()
    });
    let ended = ended.map_err(|error| format!("Git: {error}"))?;
    if ended.status.success() {
        return Ok(ended.stdout);
    }
    let said = String::from_utf8_lossy(&ended.stderr);
    let said = said.lines().find(|line| !line.trim().is_empty());
    Err(format!("Git: {}", said.unwrap_or("it failed")))
}

fn line(command: &mut Command) -> Result<String, String> {
    let bytes = output(command, b"")?;
    let text = String::from_utf8(bytes).map_err(|_| "Git: a name that is not UTF-8")?;
    Ok(text.trim_end_matches('\n').to_owned())
}

/// The names of a list that Git ends with NUL.
fn names(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    list.split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
}

/// `folder` as it is now, as a tree of its repository: what the last commit holds and what changed
/// since, less what is private (`guards::private`) and the repositories inside it, both named.
/// `index`: a file of ours in place of the repository's, which is left as it is.
fn tree(folder: &Path, index: &Path) -> Result<(String, Vec<String>), String> {
    let settings = Settings::of(folder)?;
    let git = || {
        let mut command = settings.git(folder);
        // A file whose line ends would change is taken as Git would commit it.
        command
            .env("GIT_INDEX_FILE", index)
            .args(["-c", "core.safecrlf=false"]);
        command
    };
    let real = line(changes::git(folder).args(["rev-parse", "--git-path", "index"]))?;
    // Its copy knows which files did not change, and saves reading them all.
    match fs::copy(folder.join(real), index) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            output(git().args(["read-tree", "HEAD"]), b"")?;
        }
        copied => drop(copied.map_err(|error| error.to_string())?),
    }
    let done = (|| {
        let listed = output(
            git().args([
                "ls-files",
                "-z",
                "--modified",
                "--deleted",
                "--others",
                "--exclude-standard",
            ]),
            b"",
        )?;
        let (mut there, mut gone, mut left_out, mut size) = (vec![], vec![], vec![], 0);
        for name in names(&listed).collect::<BTreeSet<_>>() {
            let shown = String::from_utf8_lossy(name);
            let path = folder.join(&*shown);
            let info = path.symlink_metadata().ok();
            let own = shown.ends_with('/') || info.as_ref().is_some_and(|info| info.is_dir());
            let private = path
                .file_name()
                .is_some_and(|name| guards::private(&name.to_string_lossy()));
            // A name that is not UTF-8 would be read as another.
            if own || private || matches!(shown, std::borrow::Cow::Owned(_)) {
                left_out.push(shown.into_owned());
                continue;
            }
            // Its folder may have become a link: what is behind it is not the file any more.
            let mut above = Path::new(&*shown).ancestors().skip(1);
            let link =
                above.any(|dir| !dir.as_os_str().is_empty() && folder.join(dir).is_symlink());
            let paths = match info.filter(|_| !link) {
                Some(info) => {
                    size += info.len();
                    &mut there
                }
                None => &mut gone,
            };
            paths.extend_from_slice(name);
            paths.push(0);
        }
        if size > MOST_CHANGED {
            let most = MOST_CHANGED >> 20;
            return Err(format!(
                "the files that no commit holds are over {most} MiB: commit them, or have Git ignore them"
            ));
        }
        // Those gone first: a file may have taken the place of their folder.
        let changes: [(&[&str], _); 2] = [
            (&["--force-remove"], gone),
            (&["--add", "--remove", "--replace"], there),
        ];
        for (how, paths) in changes {
            if !paths.is_empty() {
                let mut update = git();
                update.arg("update-index").args(how).args(["-z", "--stdin"]);
                output(&mut update, &paths)?;
            }
        }
        Ok((line(git().arg("write-tree"))?, left_out))
    })();
    let _ = fs::remove_file(index);
    done
}

impl Base {
    /// The state of `folder` now, kept in its repository; `dir`: the copies of the session.
    pub fn of(folder: &Path, guards: &Guards, dir: &Path) -> Result<Self, String> {
        let root = folder
            .ancestors()
            .find(|dir| guards::exists(&dir.join(".git")))
            .ok_or("this folder is in no Git repository, and none is made")?;
        let marker = root.join(".git");
        // Out of the folder, or kept from the task since the run started: its settings, which
        // name programs that Git runs, are the user's.
        let theirs = !marker.starts_with(folder)
            || (guards.list.iter()).any(|(path, secret)| !secret && *path == marker);
        if !theirs {
            return Err(
                "this session made the repository itself, and its settings are not used outside the sandbox"
                    .into(),
            );
        }
        let found = line(git(folder).args(["rev-parse", "--show-toplevel"]))?;
        if Path::new(&found) != root {
            return Err("this repository keeps its files in another folder".into());
        }
        let head = changes::head(folder)?
            .ok_or("this repository has no commit yet, which a copy starts from")?;
        let (tree, _) = tree(folder, &dir.join("index"))?;
        let mut commit = head.clone();
        if line(git(folder).args(["rev-parse", "HEAD^{tree}"]))? != tree {
            let message = "The folder of a Bash session, as its sub-agents got it";
            let made = ["commit-tree", &tree, "-p", &head, "-m", message];
            commit = line(git(folder).args(AUTHOR).args(made))?;
        }
        Ok(Self {
            root: root.to_path_buf(),
            prefix: folder.strip_prefix(root).unwrap_or(folder).to_path_buf(),
            commit,
        })
    }

    /// A new copy, whose record is in `dir`.
    pub fn copy(&self, dir: &Path) -> Result<Copy, String> {
        let last = kept(dir).iter().map(Copy::number).max().unwrap_or(0);
        let record = dir.join(format!("{}.json", last + 1));
        let name = name(&record).ok_or("the copies of a session are in its own folder")?;
        let root = changes::beside(&self.root)?.join(name);
        let copy = Copy {
            project: self.root.clone(),
            // Joined to nothing, it would end with a separator.
            folder: match self.prefix.as_os_str().is_empty() {
                true => root.clone(),
                false => root.join(&self.prefix),
            },
            root,
            base: self.commit.clone(),
            record,
            told: false,
        };
        File::create_new(&copy.record).map_err(|error| error.to_string())?;
        let made = copy.write().and_then(|()| {
            changes::add(&copy.project, &copy.root, &copy.base, None)?;
            // One that holds nothing Git knows is in no commit.
            fs::create_dir_all(&copy.folder).map_err(|error| error.to_string())
        });
        match made {
            Ok(()) => Ok(copy),
            Err(why) => {
                let _ = copy.discard();
                Err(why)
            }
        }
    }
}

/// `bash-<session>-3` for `<session>/copies/3.json`.
fn name(record: &Path) -> Option<String> {
    let session = record.parent()?.parent()?.file_name()?.to_str()?;
    Some(format!("bash-{session}-{}", record.file_stem()?.to_str()?))
}

/// The copies recorded in `dir`, in their order.
fn kept(dir: &Path) -> Vec<Copy> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut copies: Vec<Copy> = entries
        .filter_map(|entry| {
            let record = entry.path();
            record.extension().filter(|kind| *kind == "json")?;
            let row: Value = serde_json::from_slice(&fs::read(&record).ok()?).unwrap_or_default();
            let path = |key: &str| PathBuf::from(row[key].as_str().unwrap_or_default());
            Some(Copy {
                project: path("project"),
                root: path("root"),
                folder: path("folder"),
                base: row["base"].as_str().unwrap_or_default().to_owned(),
                record,
                told: row["told"] == true,
            })
        })
        .collect();
    copies.sort_by_key(Copy::number);
    copies
}

/// Removes the copies recorded in `dir` that hold nothing `folder` lacks, or all of them
/// (`whatever`): the root of each other, with why it stays.
pub fn settle(dir: &Path, folder: &Path, whatever: bool) -> Result<Vec<(PathBuf, Held)>, String> {
    let mut left = Vec::new();
    for copy in kept(dir) {
        let there = copy.root.is_dir() && !whatever;
        match there.then(|| copy.holds(folder)).flatten() {
            Some(why) => left.push((copy.root, why)),
            None => copy.discard()?,
        }
    }
    Ok(left)
}

/// The copies that a turn left without a word to its main agent, which a Stop or a crash ended
/// first: what they hold, said once.
pub fn untold(dir: &Path, folder: &Path) -> Option<String> {
    let mut text = String::new();
    for mut copy in kept(dir) {
        if copy.told || !copy.root.is_dir() {
            continue;
        }
        match copy.read() {
            Ok(changed) if changed.nothing() || copy.holds(folder).is_none() => {
                let _ = copy.discard();
            }
            Ok(changed) => {
                text += &format!("\n{}\n", copy.describe(&changed));
                copy.tell();
            }
            Err(_) => {}
        }
    }
    (!text.is_empty()).then(|| {
        format!(
            "[From the harness: the last turn ended before you got the work of these sub-agents.]\n{text}"
        )
    })
}

impl Copy {
    fn number(&self) -> u64 {
        let stem = self.record.file_stem().and_then(|stem| stem.to_str());
        stem.and_then(|stem| stem.parse().ok()).unwrap_or(0)
    }

    fn patch(&self) -> PathBuf {
        self.record.with_extension("patch")
    }

    fn write(&self) -> Result<(), String> {
        let row = json!({"project": self.project, "root": self.root, "folder": self.folder,
            "base": self.base, "told": self.told});
        let next = self.record.with_extension("next");
        fs::write(&next, row.to_string())
            .and_then(|()| fs::rename(&next, &self.record))
            .map_err(|error| error.to_string())
    }

    /// The main agent gets what it holds. Not noted, it gets it twice.
    pub fn tell(&mut self) {
        self.told = true;
        let _ = self.write();
    }

    /// What changed in it, its patch written beside its record. Once nothing works in it.
    pub fn read(&self) -> Result<Changed, String> {
        let index = self.record.with_extension("index");
        let (tree, mut left_out) = tree(&self.folder, &index)?;
        let loose = changes::Loose::of(&self.root)?;
        left_out.extend(loose.submodules.into_iter().chain(loose.ignored));
        // The plumbing's own form, whatever the user's settings of `git diff`.
        let diff = |form: &[&str]| {
            let mut command = git(&self.folder);
            command
                .args(["diff-tree", "-r", "--no-renames", "--relative"])
                .args(form)
                .args([&self.base, &tree]);
            command
        };
        let listed = output(&mut diff(&["--name-status", "-z"]), b"")?;
        let listed: Vec<_> = names(&listed).map(String::from_utf8_lossy).collect();
        let files = listed.chunks(2).map(|pair| pair.join(" ")).collect();
        let file = File::create(self.patch()).map_err(|error| error.to_string())?;
        let form = [
            "-p",
            "--binary",
            "--full-index",
            "--no-ext-diff",
            "--no-textconv",
        ];
        let written = diff(&form).stdout(file).status();
        if !written.is_ok_and(|status| status.success()) {
            return Err("Git could not write the patch".into());
        }
        let size = fs::metadata(self.patch()).map_or(0, |info| info.len());
        let too_large = size > MOST_PATCH;
        if too_large {
            let _ = fs::remove_file(self.patch());
        }
        Ok(Changed {
            files,
            left_out,
            too_large,
        })
    }

    /// What it holds that `folder` does not, for the user. None: its patch comes off there as a
    /// whole.
    fn holds(&self, folder: &Path) -> Option<Held> {
        let changed = match self.read() {
            Ok(changed) => changed,
            Err(why) => return Some(Held::unknown(format!("it could not be compared: {why}"))),
        };
        let applied = || {
            // As in the sandbox of a folder beneath its repository, which it does not see: the
            // names of the patch are those of the folder.
            let above = folder.parent().unwrap_or(folder);
            let Ok(settings) = Settings::of(folder) else {
                return false;
            };
            let mut apply = settings.git(folder);
            apply
                .env("GIT_CEILING_DIRECTORIES", above)
                .args(["apply", "--check", "--reverse"])
                .arg(self.patch());
            !changed.too_large && apply.status().is_ok_and(|status| status.success())
        };
        if !changed.left_out.is_empty() {
            let names = changes::few(&changed.left_out);
            let reason = format!("no patch carries some of its files: {names}");
            return Some(Held::files(reason, changed.left_out));
        }
        if changed.nothing() || applied() {
            return None;
        }
        let names: Vec<String> = (changed.files.iter())
            .map(|file| {
                file.split_once(' ')
                    .map_or(&**file, |(_, name)| name)
                    .to_owned()
            })
            .collect();
        let reason = format!(
            "the session's folder does not have its changes as they were made: {}",
            changes::few(&names)
        );
        Some(Held::files(reason, names))
    }

    /// Removes it with its record. The repository, its branches and its commits stay.
    pub fn discard(&self) -> Result<(), String> {
        if !self.root.as_os_str().is_empty() {
            let name = name(&self.record).unwrap_or_default();
            changes::discard(&self.project, &self.root, name.as_ref())?;
        }
        for kind in ["patch", "json"] {
            match fs::remove_file(self.record.with_extension(kind)) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.to_string()),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn place(&self) -> String {
        let root = self.root.display();
        format!("It works in its own copy of the repository, {root}.")
    }

    /// What the main agent does with it.
    pub fn describe(&self, changed: &Changed) -> String {
        let mut text = format!(
            "[It worked in its own copy of the repository, {}, which your commands cannot open. Your \
             working directory has none of its changes yet.",
            self.root.display()
        );
        let named = changed.files.len().min(NAMED);
        if named > 0 {
            text += &format!("\nChanged there: {}", changed.files[..named].join(", "));
            if changed.files.len() > named {
                text += &format!(" and {} more", changed.files.len() - named);
            }
            let patch = self.patch();
            let quoted = quote(&patch.to_string_lossy());
            let mut apply = format!("git apply {quoted}");
            // Beneath its repository, a folder does not see it: Git, which would stop at a
            // `.git` that it cannot read, is told not to look above.
            if self.folder != self.root
                && let Ok(inside) = self.folder.strip_prefix(&self.root)
                && let Some(above) = self.project.join(inside).parent()
            {
                let above = quote(&above.to_string_lossy());
                apply = format!("GIT_CEILING_DIRECTORIES={above} {apply}");
            }
            text += &match changed.too_large {
                true => format!(
                    "\nTheir diff is over {} MiB: ask the user to take them from the copy.",
                    MOST_PATCH >> 20
                ),
                false => format!(
                    "\nTheir diff from {}, your working directory as it was when you called: {}\nTo \
                     integrate it, from the working directory: `{apply}`. All of it or \
                     nothing: in a conflict Git names the files and changes none.",
                    &self.base[..self.base.len().min(12)],
                    patch.display()
                ),
            };
        }
        if !changed.left_out.is_empty() {
            text += &format!(
                "\nLeft in the copy, private files, files that Git ignores or repositories of their \
                 own: {}",
                changed.left_out.join(", ")
            );
        }
        text + "]"
    }
}

impl Changed {
    pub fn nothing(&self) -> bool {
        self.files.is_empty() && self.left_out.is_empty()
    }
}

/// The files that several of `works` changed, `(number, what it changed)`: their patches may not
/// go together.
pub fn shared(works: &[(usize, &Changed)]) -> Option<String> {
    let mut who = std::collections::BTreeMap::<&str, Vec<String>>::new();
    for (n, changed) in works {
        for file in &changed.files {
            let name = file.split_once(' ').map_or(&**file, |(_, name)| name);
            who.entry(name).or_default().push(n.to_string());
        }
    }
    let shared: Vec<String> = who
        .into_iter()
        .filter(|(_, by)| by.len() > 1)
        .map(|(name, by)| format!("{name} ({})", by.join(", ")))
        .collect();
    (!shared.is_empty()).then(|| {
        format!(
            "[Changed in several copies, so one patch may refuse to apply after another: {}]",
            shared.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Repository {
        _dir: tempfile::TempDir,
        project: PathBuf,
        copies: PathBuf,
    }

    /// Without the settings of whoever runs the tests.
    fn run(folder: &Path, args: &[&str]) -> String {
        let mut command = git(folder);
        command.env("GIT_CONFIG_GLOBAL", "/dev/null");
        line(command.args(AUTHOR).args(args)).unwrap()
    }

    /// A repository with one commit, and the folder of a session's copies.
    fn repository() -> Repository {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (project, copies) = (root.join("project"), root.join("data/session/copies"));
        fs::create_dir_all(project.join("src")).unwrap();
        fs::create_dir_all(&copies).unwrap();
        run(&project, &["init", "-q"]);
        fs::write(project.join("src/a.txt"), "1\n2\n3\n").unwrap();
        fs::write(project.join("b.txt"), "b\n").unwrap();
        run(&project, &["add", "."]);
        run(&project, &["commit", "-qm", "Initial"]);
        Repository {
            _dir: dir,
            project,
            copies,
        }
    }

    impl Repository {
        fn base(&self, folder: &Path) -> Result<Base, String> {
            Base::of(folder, &Guards::open(folder, None), &self.copies)
        }

        /// A copy whose sub-agent writes `text` in `b.txt`.
        fn written(&self, text: &str) -> Copy {
            let copy = self
                .base(&self.project)
                .unwrap()
                .copy(&self.copies)
                .unwrap();
            fs::write(copy.folder.join("b.txt"), text).unwrap();
            copy
        }

        fn apply(&self, copy: &Copy) {
            run(&self.project, &["apply", copy.patch().to_str().unwrap()]);
        }
    }

    #[test]
    fn a_copy_starts_from_the_uncommitted_work_and_the_index_of_the_user_stays() {
        let r = repository();
        // Staged, then changed again: the file as it is now.
        fs::write(r.project.join("b.txt"), "staged\n").unwrap();
        run(&r.project, &["add", "b.txt"]);
        fs::write(r.project.join("b.txt"), "now\n").unwrap();
        fs::remove_file(r.project.join("src/a.txt")).unwrap();
        fs::write(r.project.join("new.txt"), "new\n").unwrap();
        fs::write(r.project.join(".env.local"), "KEY=1\n").unwrap();
        // A repository of its own inside: named by no commit of this one.
        fs::create_dir(r.project.join("inside")).unwrap();
        run(&r.project.join("inside"), &["init", "-q"]);
        fs::write(r.project.join("inside/x"), "x").unwrap();
        // The user signs their commits: ours is none of them.
        for (key, value) in [
            ("commit.gpgSign", "true"),
            ("gpg.program", "/usr/bin/false"),
        ] {
            run(&r.project, &["config", key, value]);
        }
        let before = run(&r.project, &["status", "--porcelain"]);
        let base = r.base(&r.project).unwrap();
        let copy = base.copy(&r.copies).unwrap();
        assert_eq!(run(&r.project, &["status", "--porcelain"]), before);
        assert_eq!(
            fs::read_to_string(copy.folder.join("b.txt")).unwrap(),
            "now\n"
        );
        assert!(copy.folder.join("new.txt").exists());
        for absent in ["src/a.txt", ".env.local", "inside"] {
            assert!(!copy.folder.join(absent).exists(), "{absent}");
        }
        assert_ne!(copy.base, run(&r.project, &["rev-parse", "HEAD"]));
        assert_eq!(
            run(&r.project, &["branch", "-a", "--contains", &copy.base]),
            ""
        );
        assert!(copy.read().unwrap().nothing());
        // Nothing uncommitted: the user's own commit.
        run(&r.project, &["checkout", "-q", "--force", "HEAD"]);
        run(&r.project, &["clean", "-qffd"]);
        assert_eq!(
            r.base(&r.project).unwrap().commit,
            run(&r.project, &["rev-parse", "HEAD"])
        );
    }

    /// Whatever became of its files, the patch of a copy makes the same of the folder's.
    #[test]
    fn a_patch_carries_every_kind_of_change() {
        let r = repository();
        for name in ["linked/x", "flat/y", "run.sh", "old name"] {
            fs::create_dir_all(r.project.join(name).parent().unwrap()).unwrap();
            fs::write(r.project.join(name), name).unwrap();
        }
        let copy = r.base(&r.project).unwrap().copy(&r.copies).unwrap();
        let at = |name: &str| copy.folder.join(name);
        // A folder that becomes a link out of the copy: the link is taken, never what it leads to.
        let secret = r.project.parent().unwrap().join("secret");
        fs::create_dir(&secret).unwrap();
        fs::write(secret.join("x"), "the user's").unwrap();
        fs::remove_dir_all(at("linked")).unwrap();
        crate::os::link(&secret, &at("linked")).unwrap();
        fs::remove_dir_all(at("flat")).unwrap();
        fs::write(at("flat"), "a file now").unwrap();
        fs::rename(at("old name"), at("new\nname")).unwrap();
        crate::os::set_executable(&at("run.sh")).unwrap();
        fs::write(at("b.txt"), b"\0\xffbinary").unwrap();
        fs::write(at("empty"), "").unwrap();
        let changed = copy.read().unwrap();
        assert!(
            changed.left_out.is_empty() && changed.files.len() == 9,
            "{:?}",
            changed.files
        );
        assert!(
            !fs::read_to_string(copy.patch())
                .unwrap()
                .contains("the user's")
        );
        r.apply(&copy);
        assert_eq!(fs::read_link(r.project.join("linked")).unwrap(), secret);
        assert_eq!(fs::read(r.project.join("flat")).unwrap(), b"a file now");
        assert_eq!(fs::read(r.project.join("b.txt")).unwrap(), b"\0\xffbinary");
        assert!(r.project.join("new\nname").exists() && !r.project.join("old name").exists());
        assert!(crate::os::is_executable(
            &fs::metadata(r.project.join("run.sh")).unwrap()
        ));
        assert!(r.project.join("empty").exists());
        settle(&r.copies, &r.project, false).unwrap();
        assert!(!copy.root.exists());
    }

    /// Only what the session's folder holds goes: the rest is the user's to look at.
    #[test]
    fn copies_leave_once_their_work_is_in_the_folder() {
        let r = repository();
        let (taken, left, idle) = (r.written("one\n"), r.written("two\n"), r.written("b\n"));
        let kept_env = r.written("one\n");
        fs::write(kept_env.folder.join(".env"), "PORT=1\n").unwrap();
        for copy in [&taken, &left, &kept_env] {
            assert_eq!(copy.read().unwrap().files, ["M b.txt"]);
        }
        r.apply(&taken);
        settle(&r.copies, &r.project, false).unwrap();
        let there = [&taken, &left, &idle, &kept_env].map(|copy| copy.root.exists());
        assert_eq!(there, [false, true, false, true]);
        assert_eq!(kept(&r.copies).len(), 2);
        // Its number is not given again while its record is there.
        assert_eq!(r.written("b\n").number(), kept_env.number() + 1);
        // Changed again since, the folder does not hold it any more as it was.
        let again = r.base(&r.project).unwrap().copy(&r.copies).unwrap();
        fs::write(again.folder.join("src/a.txt"), "1\nin copy\n3\n").unwrap();
        again.read().unwrap();
        r.apply(&again);
        fs::write(r.project.join("src/a.txt"), "1\nin copy, then here\n3\n").unwrap();
        settle(&r.copies, &r.project, false).unwrap();
        assert!(again.root.exists());
    }

    /// No patch carries what Git ignores: the user's own keeps the copy, and is named. What a
    /// package manager or a build makes again does not.
    #[test]
    fn ignored_files_keep_a_copy_unless_they_are_made_again() {
        let r = repository();
        let exclude = "node_modules/\n.env\n*.sqlite\n";
        fs::write(r.project.join(".git/info/exclude"), exclude).unwrap();
        let with = |names: &[&str]| {
            let copy = r.written("b\n");
            for name in names {
                let file = copy.folder.join(name);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, "SECRET=hunter2\n").unwrap();
            }
            copy
        };
        let packages = ["node_modules/x/index.js", "node_modules/x/.env"];
        let (env, modules) = (with(&[".env"]), with(&packages));
        let both = with(&[&packages[..], &["data/app.sqlite"]].concat());
        let there = || [&env, &modules, &both].map(|copy| copy.root.exists());
        // The main agent is told of them too, at the next turn when this one did not end.
        let text = untold(&r.copies, &r.project).unwrap();
        for named in ["of their own: .env", "of their own: data/app.sqlite"] {
            assert!(text.contains(named), "{text}");
        }
        assert!(!text.contains("hunter2") && !text.contains("node_modules"));
        assert_eq!(there(), [true, false, true]);
        let left = settle(&r.copies, &r.project, false).unwrap();
        let why: Vec<_> = left.iter().map(|(_, held)| held.reason.as_str()).collect();
        let reason = |name: &str| format!("no patch carries some of its files: {name}");
        assert_eq!(why, [reason(".env"), reason("data/app.sqlite")]);
        assert_eq!(left[0].1.files, [".env"]);
        assert_eq!(there(), [true, false, true]);
        settle(&r.copies, &r.project, true).unwrap();
        assert_eq!(there(), [false; 3]);
    }

    #[test]
    fn a_copy_left_without_a_word_is_told_once() {
        let r = repository();
        let (stopped, mut told) = (r.written("half\n"), r.written("whole\n"));
        let idle = r.written("b\n");
        told.tell();
        // Its record alone: the crash came before the copy.
        fs::write(r.copies.join("9.json"), "").unwrap();
        let text = untold(&r.copies, &r.project).unwrap();
        assert!(
            text.contains(stopped.root.to_str().unwrap())
                && text.contains("Changed there: M b.txt")
        );
        assert!(!text.contains(told.root.to_str().unwrap()), "{text}");
        assert!(!idle.root.exists());
        assert!(untold(&r.copies, &r.project).is_none());
        settle(&r.copies, &r.project, false).unwrap();
        assert!(!r.copies.join("9.json").exists() && stopped.root.exists() && told.root.exists());
    }

    /// A repository whose settings a task may have written runs nothing on the host, and one that
    /// keeps its files elsewhere opens nothing there.
    #[test]
    fn a_repository_that_is_not_the_user_s_is_refused() {
        let r = repository();
        let of = |guards: &Guards| Base::of(&r.project, guards, &r.copies).err().unwrap();
        assert!(of(&Guards::default()).contains("this session made the repository itself"));
        let elsewhere = r.project.parent().unwrap().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        run(
            &r.project,
            &["config", "core.worktree", elsewhere.to_str().unwrap()],
        );
        assert!(r.base(&r.project).err().unwrap().contains("another folder"));
        let nowhere = tempfile::tempdir().unwrap();
        let nowhere = nowhere.path().canonicalize().unwrap();
        assert!(
            r.base(&nowhere)
                .err()
                .unwrap()
                .contains("in no Git repository, and none is made")
        );
        assert!(!nowhere.join(".git").exists());
    }

    #[test]
    fn only_a_copy_of_the_session_is_ever_removed() {
        let r = repository();
        let copy = r.written("one\n");
        let theirs = Copy {
            root: r.project.clone(),
            ..copy.clone()
        };
        assert!(theirs.discard().is_err());
        assert!(r.project.join("b.txt").exists());
        copy.discard().unwrap();
        assert!(!copy.root.exists() && !copy.record.exists());
        assert!(
            !copy.root.parent().unwrap().exists(),
            "an empty folder is left beside the project"
        );
        assert_eq!(run(&r.project, &["worktree", "list"]).lines().count(), 1);
    }

    #[test]
    fn a_notice_names_a_few_files_and_what_no_patch_carries() {
        let r = repository();
        let copy = r.written("one\n");
        let files = (0..40).map(|n| format!("A {n}.txt")).collect();
        let left_out = vec![".env".to_owned()];
        let changed = Changed {
            files,
            left_out,
            too_large: false,
        };
        let text = copy.describe(&changed);
        assert!(
            text.contains("A 29.txt and 10 more") && !text.contains("A 30.txt"),
            "{text}"
        );
        assert!(
            text.contains(&format!("`git apply '{}'`", copy.patch().display())),
            "{text}"
        );
        assert!(text.contains("or repositories of their own: .env"));
        let too_large = Changed {
            too_large: true,
            ..changed
        };
        let text = copy.describe(&too_large);
        assert!(
            !text.contains("git apply") && text.contains("over 64 MiB"),
            "{text}"
        );
        let other = Changed {
            files: vec!["M 3.txt".into(), "D x".into()],
            left_out: vec![],
            too_large: false,
        };
        let shared = shared(&[(1, &too_large), (3, &other)]).unwrap();
        assert!(shared.ends_with("another: 3.txt (1, 3)]"), "{shared}");
        assert!(super::shared(&[(1, &other)]).is_none());
    }
}
