//! A task writes the settings of the repository once they were read: the command that follows
//! runs none of the programs they name, and does what it does without them.
use super::*;
use crate::checkpoint::IDENTITY;
use crate::command::{command, command_checkout, command_direct, git_direct, starts_nothing};
use crate::tests::init_repo;
use crate::worktree::{linked_git_dir, Worktree};
use std::ffi::OsString;

struct Bench {
    dir: tempfile::TempDir,
    repo: PathBuf,
    ran: PathBuf,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let ran = dir.path().join("ran");
        Self { dir, repo, ran }
    }

    /// Runs `args` on settings that were read before a task wrote its own.
    #[track_caller]
    fn raced(&self, dir: &Path, args: &[&str]) -> String {
        let before = self.settings();
        for plant in [Self::plant_config, Self::plant_common_dir] {
            let mut late = command_checkout(dir).unwrap();
            plant(self);
            // Of the same size as before: git compares the content.
            self.write("changed\n");
            let said = late.args(args).envs(IDENTITY).output().unwrap();
            assert!(!self.ran.exists(), "{args:?} ran a program");
            std::fs::write(self.repo.join(".git/config"), &before).unwrap();
            let _ = std::fs::remove_file(self.repo.join(".git/commondir"));
            assert!(said.status.success(), "{args:?}: {said:?}");
            if args[0] != "status" {
                return String::from_utf8(said.stdout).unwrap().trim().to_owned();
            }
        }
        String::new()
    }

    fn settings(&self) -> Vec<u8> {
        std::fs::read(self.repo.join(".git/config")).unwrap()
    }

    fn write(&self, text: &str) {
        std::fs::write(self.repo.join("README.md"), text).unwrap();
    }

    fn programs(&self) -> String {
        let program = format!("touch '{}'; cat", self.ran.display());
        let mut text = format!(
            "[filter \"late\"]\n\tclean = {program:?}\n\tsmudge = {program:?}\n\
             [merge \"late\"]\n\tdriver = {program:?}\n\
             [core]\n\tsshCommand = {program:?}\n"
        );
        for event in [
            "reference-transaction",
            "post-index-change",
            "post-checkout",
        ] {
            text +=
                &format!("[hook \"own-{event}\"]\n\tevent = {event}\n\tcommand = {program:?}\n");
        }
        text
    }

    fn plant_config(&self) {
        let text = [self.settings(), self.programs().into_bytes()].concat();
        std::fs::write(self.repo.join(".git/config"), text).unwrap();
    }

    /// Where the settings are read from, which a session in place can say on Linux.
    fn plant_common_dir(&self) {
        let evil = self.dir.path().join("evil");
        let _ = std::fs::remove_dir_all(&evil);
        let copied = Command::new("cp")
            .arg("-R")
            .args([self.repo.join(".git"), evil.clone()])
            .status();
        assert!(copied.unwrap().success());
        let text = [self.settings(), self.programs().into_bytes()].concat();
        std::fs::write(evil.join("config"), text).unwrap();
        std::fs::write(self.repo.join(".git/commondir"), "../../evil\n").unwrap();
    }

    /// What names the drivers is data, which a task writes too.
    fn attributes(&self) {
        std::fs::create_dir_all(self.repo.join(".git/info")).unwrap();
        let text = "* filter=late merge=late diff=late\n";
        std::fs::write(self.repo.join(".git/info/attributes"), text).unwrap();
    }
}

#[test]
fn settings_written_after_they_were_read_name_nothing_git_runs() {
    let bench = Bench::new();
    bench.attributes();
    let head = git_direct(&bench.repo, ["rev-parse", "HEAD"], &[]).unwrap();
    // The checks see the trap: git itself falls into it.
    let before = bench.settings();
    bench.plant_config();
    bench.write("trapped\n");
    let _ = crate::command::bare(&bench.repo, None)
        .arg("status")
        .output();
    assert!(bench.ran.exists());
    std::fs::remove_file(&bench.ran).unwrap();
    std::fs::write(bench.repo.join(".git/config"), before).unwrap();

    bench.raced(&bench.repo, &["status", "--porcelain"]);
    bench.raced(&bench.repo, &["add", "-A"]);
    let tree = bench.raced(&bench.repo, &["write-tree"]);
    let next = bench.raced(
        &bench.repo,
        &["commit-tree", &tree, "-p", &head, "-m", "next"],
    );
    bench.raced(&bench.repo, &["update-ref", "refs/orcharness/x", &next]);
    assert_eq!(
        git_direct(&bench.repo, ["show", "refs/orcharness/x:README.md"], &[]).unwrap(),
        "changed"
    );
    bench.raced(&bench.repo, &["read-tree", "--reset", "-u", &head]);
    // The merge asks for the driver.
    git_direct(&bench.repo, ["reset", "-q", "--hard", &head], &[]).unwrap();
    let identity: Vec<(&str, &OsStr)> =
        IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
    bench.write("ours\n");
    git_direct(&bench.repo, ["commit", "-qam", "ours"], &identity).unwrap();
    let mut merge = command_direct(&bench.repo).unwrap();
    bench.plant_config();
    let merged = merge
        .args(["merge-tree", "--write-tree", "HEAD", &next])
        .output()
        .unwrap();
    assert_eq!(merged.status.code(), Some(1), "a conflict: {merged:?}");
    assert!(!bench.ran.exists());
}

#[test]
fn a_worktree_made_on_settings_read_once_is_the_repository_s() {
    let bench = Bench::new();
    bench.attributes();
    let path = bench.dir.path().join("wt");
    let git = command_direct(&bench.repo).unwrap();
    bench.plant_config();
    git.add_worktree(&path, "HEAD").unwrap();
    assert!(!bench.ran.exists());
    // Told by the worktree, and by the repository: the directory of the command is gone.
    let common = orcharness_kernel_platform::canonicalize(bench.repo.join(".git")).unwrap();
    let link = std::fs::read_to_string(path.join(".git")).unwrap();
    let named = Path::new(link.strip_prefix("gitdir: ").unwrap().trim_end());
    assert_eq!(named, common.join("worktrees/wt"));
    let path = orcharness_kernel_platform::canonicalize(path).unwrap();
    assert_eq!(linked_git_dir(&bench.repo, &path).unwrap(), named);
    let told = std::fs::read_to_string(named.join("commondir")).unwrap();
    let told = orcharness_kernel_platform::canonicalize(named.join(told.trim())).unwrap();
    assert_eq!(told, common);
    let status = Command::new("git")
        .arg("-C")
        .arg(&path)
        .args(["-c", "core.fsmonitor=false", "rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
}

/// A sparse checkout keeps its settings in each worktree: without them, the files that are not
/// there would read as deleted.
#[test]
fn a_worktree_of_a_sparse_checkout_stays_sparse() {
    let bench = Bench::new();
    let identity: Vec<(&str, &OsStr)> =
        IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
    for folder in ["kept", "left"] {
        std::fs::create_dir(bench.repo.join(folder)).unwrap();
        std::fs::write(bench.repo.join(folder).join("f"), "x\n").unwrap();
    }
    git_direct(&bench.repo, ["add", "-A"], &[]).unwrap();
    git_direct(&bench.repo, ["commit", "-qm", "folders"], &identity).unwrap();
    let sparse = Command::new("git")
        .arg("-C")
        .arg(&bench.repo)
        .args(["sparse-checkout", "set", "--cone", "kept"])
        .output()
        .unwrap();
    assert!(sparse.status.success(), "{sparse:?}");
    let task = Worktree::create(&bench.repo, &bench.dir.path().join("wt"), "t-1", "HEAD").unwrap();
    assert!(task.path.join("kept/f").exists() && !task.path.join("left").exists());
    let checkpoint = task.checkpoint("turn", bench.dir.path()).unwrap();
    assert!(checkpoint.unchanged, "{:?}", checkpoint.changes);
    std::fs::write(task.path.join("kept/f"), "y\n").unwrap();
    let checkpoint = task.checkpoint("turn", bench.dir.path()).unwrap();
    let changed: Vec<_> = checkpoint.changes.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(changed, ["kept/f"]);
}

/// The folders git just made may be open to a session in place, which puts a link there before
/// orcharness completes them.
#[test]
fn a_link_put_in_a_new_worktree_leads_no_writing_elsewhere() {
    use std::os::unix::fs::symlink;
    let bench = Bench::new();
    for (key, value) in [("extensions.worktreeConfig", "true"), ("core.abbrev", "12")] {
        git_direct(&bench.repo, ["config", key, value], &[]).unwrap();
    }
    git_direct(
        &bench.repo,
        ["config", "--worktree", "core.bigFileThreshold", "1m"],
        &[],
    )
    .unwrap();
    let victim = bench.dir.path().join("victim");
    let made = |name: &str| {
        let path = bench.dir.path().join(name);
        let mut git = command_direct(&bench.repo).unwrap();
        let args = ["worktree", "add", "--detach", "--quiet"].map(OsStr::new);
        let args = args.into_iter().chain([path.as_os_str()]);
        run(&mut git.command, args, &[]).unwrap();
        (git, path, bench.repo.join(".git/worktrees").join(name))
    };

    // In the place of the settings, then of the file that names the repository.
    let (git, path, entry) = made("one");
    std::fs::write(&victim, "the user's\n").unwrap();
    symlink(&victim, entry.join("config.worktree")).unwrap();
    git.settled.complete(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "the user's\n");
    let own = std::fs::read_to_string(entry.join("config.worktree")).unwrap();
    assert!(own.contains("bigfilethreshold"), "{own}");

    let (git, path, entry) = made("two");
    let instead = &git.settled.common.as_ref().unwrap().1;
    let told = format!(
        "gitdir: {}\n",
        instead.path().join("worktrees/two").display()
    );
    std::fs::write(&victim, &told).unwrap();
    std::fs::remove_file(path.join(".git")).unwrap();
    symlink(&victim, path.join(".git")).unwrap();
    git.settled.complete(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), told);
    let link = path.join(".git");
    assert!(link.symlink_metadata().unwrap().is_file());
    let named = std::fs::read_to_string(link).unwrap();
    let there = orcharness_kernel_platform::canonicalize(entry).unwrap();
    assert_eq!(named, format!("gitdir: {}\n", there.display()));

    // In the place of the folder itself: refused.
    let (git, path, entry) = made("three");
    let elsewhere = bench.dir.path().join("elsewhere");
    std::fs::rename(&entry, &elsewhere).unwrap();
    symlink(&elsewhere, &entry).unwrap();
    assert!(git.settled.complete(&path).is_err());
    assert!(!elsewhere.join("config.worktree").exists());
}

/// Written as git reads it, whatever the names and the values hold.
#[test]
fn the_settings_kept_are_those_of_the_repository_to_the_byte() {
    let bench = Bench::new();
    let set = |key: &str, value: &str| {
        git_direct(&bench.repo, ["config", "--add", key, value], &[]).unwrap();
    };
    for (key, value) in [
        ("core.abbrev", "12"),
        (
            "merge.a \"quoted\" \\ name.é.name",
            "two\nlines \"and\" \\ # ; \ttab ",
        ),
        ("merge.conflictStyle", "diff3"),
        ("merge.twice", "one"),
        ("merge.twice", "two"),
        ("filter.empty.clean", ""),
        ("merge.own.driver", "sh -c x"),
        ("diff.own.textconv", "sh -c x"),
        ("diff.own.command", "sh -c x"),
        ("diff.external", "sh -c x"),
        ("hook.a=b.command", "sh -c x"),
        ("http.extraHeader", "Authorization: secret"),
        ("remote.origin.url", "https://u:secret@h/r"),
        ("include.path", "/nowhere"),
        ("extensions.worktreeConfig", "true"),
    ] {
        set(key, value);
    }
    let file = bench.repo.join(".git/config");
    let bare = [bench.settings(), b"[merge]\n\talone\n".to_vec()].concat();
    std::fs::write(&file, bare).unwrap();
    git_direct(
        &bench.repo,
        ["config", "--worktree", "core.bigFileThreshold", "1m"],
        &[],
    )
    .unwrap();

    let read = |git: Command| {
        let listing = Listing::read(git).unwrap();
        let entries = listing.entries();
        let entries = entries.filter(|(scope, ..)| matches!(*scope, b"local" | b"worktree"));
        entries
            .map(|(_, key, value)| (key.to_vec(), value.map(<[u8]>::to_vec)))
            .collect::<Vec<_>>()
    };
    let there = read(crate::command::bare(&bench.repo, None));
    let expect = |sections: Sections| -> Vec<_> {
        let kept = there.iter().filter(|(key, _)| sections.hold(key));
        kept.cloned().collect()
    };
    for sections in [Sections::Files, Sections::Remotes] {
        let listing = Listing::read(crate::command::bare(&bench.repo, None)).unwrap();
        let own = listing
            .frozen(&bench.repo.join(".git"), sections)
            .unwrap()
            .unwrap();
        let mut git = crate::command::bare(&bench.repo, None);
        git.env("GIT_COMMON_DIR", own.path());
        assert_eq!(read(git), expect(sections));
        let text = std::fs::read(own.path().join("config")).unwrap();
        let text = String::from_utf8_lossy(&text);
        assert!(
            !text.contains("sh -c x") && !text.contains("nowhere"),
            "{text}"
        );
        assert_eq!(text.contains("secret"), sections == Sections::Remotes);
        assert!(
            text.contains("alone") && text.contains("bigfilethreshold"),
            "{text}"
        );
    }
}

#[test]
fn the_commands_left_to_the_repository_s_own_settings_start_nothing() {
    let is = |args: &[&str]| starts_nothing(&args.iter().map(OsString::from).collect::<Vec<_>>());
    for reads in [
        &["rev-parse", "HEAD"][..],
        &["worktree", "remove", "x"],
        &["cat-file"],
    ] {
        assert!(is(reads), "{reads:?}");
    }
    for runs in [
        &["worktree", "add", "x"][..],
        &["worktree"],
        &["add", "-A"],
        &["update-ref"],
        &["write-tree"],
        &["status"],
        &["-c", "x=y", "rev-parse"],
        &[],
    ] {
        assert!(!is(runs), "{runs:?}");
    }
}

/// A repository can say that an object is elsewhere, and name the program that brings it.
#[test]
fn a_missing_object_starts_no_transport_with_a_git_that_ignores_one_of_the_two_words() {
    let bench = Bench::new();
    let program = format!("touch '{}'; false", bench.ran.display());
    let missing = git_direct(&bench.repo, ["rev-parse", "HEAD:README.md"], &[]).unwrap();
    let (folder, file) = missing.split_at(2);
    std::fs::remove_file(bench.repo.join(".git/objects").join(folder).join(file)).unwrap();
    let place = bench.repo.to_str().unwrap();
    for (key, value) in [
        ("core.repositoryFormatVersion", "1"),
        ("extensions.partialClone", "o"),
        ("remote.o.promisor", "true"),
        ("remote.o.url", place),
        ("remote.o.uploadpack", &program),
        // Wins over `protocol.allow`.
        ("protocol.file.allow", "always"),
    ] {
        git_direct(&bench.repo, ["config", key, value], &[]).unwrap();
    }
    let read = |mut git: Command| {
        // Git before 2.45 does not know this one.
        git.env_remove("GIT_NO_LAZY_FETCH");
        let said = git.args(["cat-file", "blob", &missing]).output().unwrap();
        assert!(!said.status.success());
    };
    // Without the other, git runs it.
    let mut open = crate::command::bare(&bench.repo, None);
    open.env_remove("GIT_ALLOW_PROTOCOL");
    read(open);
    assert!(bench.ran.exists());
    std::fs::remove_file(&bench.ran).unwrap();

    read(crate::command::bare(&bench.repo, None));
    let git = command(&bench.repo).unwrap();
    read(git.settled.command());
    assert!(!bench.ran.exists());
    assert!(crate::worker_diff_preview(&bench.repo, "HEAD", &missing, 9).is_err());
    assert!(!bench.ran.exists());
}

/// The settings a publication refused or took are those its commands follow.
#[test]
fn a_publication_follows_the_settings_it_looked_at() {
    let bench = Bench::new();
    let url = "ssh://git@host.invalid/r";
    git_direct(&bench.repo, ["remote", "add", "origin", url], &[]).unwrap();
    let settled = crate::publish::without_repository_programs(&bench.repo).unwrap();
    bench.plant_config();
    let mut git = crate::publish::networked(&settled);
    let ssh = git.args(["config", "--local", "core.sshCommand"]).output();
    assert_eq!(String::from_utf8_lossy(&ssh.unwrap().stdout), "");
    // Read again, they are refused.
    assert!(crate::publish::without_repository_programs(&bench.repo).is_err());
}

#[test]
fn the_settings_of_a_command_go_with_it_and_are_kept_in_the_data() {
    let bench = Bench::new();
    let git = command(&bench.repo).unwrap();
    let place = git.settled.common.as_ref().unwrap().1.path().to_owned();
    assert!(place.join("config").exists());
    drop(git);
    assert!(!place.exists());
    let data = bench.dir.path().join("data");
    let left = data.join("scratch/.git-settings/orcharness-git-left");
    let recent = data.join("scratch/.git-settings/orcharness-git-recent");
    for dir in [&left, &recent] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let long_ago = std::time::SystemTime::now() - 2 * LEFT;
    std::fs::File::open(&left)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    let place = |data: &Path| Place {
        data: data.to_owned(),
        cleared: false,
    };
    let folder = place(&data).folder().unwrap();
    assert_eq!(folder, data.join("scratch/.git-settings"));
    assert!(!left.exists() && recent.exists());
    // Made when a command needs it, and never without the data.
    let new = bench.dir.path().join("new");
    assert!(place(&new).folder().is_err() && !new.exists());
    std::fs::create_dir(&new).unwrap();
    assert!(place(&new).folder().unwrap().is_dir());
}
