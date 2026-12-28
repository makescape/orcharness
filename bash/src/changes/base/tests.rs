//! Real repositories: `me`, where the session works, and `up`, that a colleague commits to.

use super::super::{none, read};
use super::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

struct Bench {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn now_ms() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.unwrap().as_millis() as u64
}

fn run(folder: &Path, who: &str, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command
        .current_dir(folder)
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), who);
        command.env(
            format!("GIT_{role}_EMAIL"),
            format!("{who}@example.invalid"),
        );
    }
    let output = command.args(args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

impl Bench {
    /// `me` is a clone of `up`, at its first commit.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let bench = Self { _dir: dir, root };
        fs::create_dir(bench.up()).unwrap();
        run(&bench.up(), "colleague", &["init", "-q", "-b", "main"]);
        // A push from `me` moves its branch.
        let push = ["config", "receive.denyCurrentBranch", "updateInstead"];
        run(&bench.up(), "colleague", &push);
        for name in ["kept.txt", "gone.txt"] {
            fs::write(bench.up().join(name), "one\ntwo\n").unwrap();
        }
        bench.colleague("first.txt");
        run(&bench.root, "me", &["clone", "-q", "up", "me"]);
        bench
    }

    fn up(&self) -> PathBuf {
        self.root.join("up")
    }

    fn me(&self) -> PathBuf {
        self.root.join("me")
    }

    fn git(&self, args: &[&str]) -> String {
        run(&self.me(), "me", args)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.me().join(name), text).unwrap();
    }

    /// A commit that adds the file `name`, in `me`: its id.
    fn commit(&self, name: &str) -> String {
        self.write(name, "mine\n");
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", name]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// The same in `up`, by a colleague.
    fn colleague(&self, name: &str) -> String {
        fs::write(self.up().join(name), "theirs\n").unwrap();
        run(&self.up(), "colleague", &["add", "."]);
        run(&self.up(), "colleague", &["commit", "-qm", name]);
        run(&self.up(), "colleague", &["rev-parse", "HEAD"])
    }

    fn start(&self) -> Start {
        Start::of(&self.me(), now_ms()).unwrap()
    }

    /// The files that changed since `start`, the base and whether the list is partial.
    fn changed(&self, start: &Start) -> (Vec<String>, String, bool) {
        // As the next daemon reads it.
        let start = Start::recorded(&start.record()).unwrap();
        told(&read(&self.me(), Some(&start)).unwrap())
    }
}

fn told(changes: &Value) -> (Vec<String>, String, bool) {
    let files = changes["files"].as_array().unwrap().iter();
    let word = |value: &Value| value.as_str().unwrap().to_owned();
    let named = |file: &Value| format!("{} {}", word(&file["status"]), word(&file["path"]));
    let partial = changes["truncated"].as_bool().unwrap();
    (files.map(named).collect(), word(&changes["base"]), partial)
}

fn files(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn what_a_session_commits_stays_in_view() {
    let bench = Bench::new();
    // The user's, before the session.
    let first = bench.commit("before.txt");
    let start = bench.start();
    assert_eq!(bench.changed(&start), (vec![], first.clone(), false));
    bench.commit("new.txt");
    fs::remove_file(bench.me().join("gone.txt")).unwrap();
    bench.write("kept.txt", "one\nchanged\n");
    bench.git(&["commit", "-qam", "More"]);
    bench.git(&["commit", "-q", "--amend", "-m", "Better said"]);
    bench.commit("undone.txt");
    bench.git(&["revert", "--no-edit", "HEAD"]);
    // On a branch of its own, brought back.
    bench.git(&["checkout", "-qb", "apart"]);
    bench.commit("apart.txt");
    bench.git(&["checkout", "-q", "main"]);
    bench.git(&["merge", "-q", "apart"]);
    // And not committed.
    bench.write("new.txt", "mine\nand now\n");
    bench.write("loose.txt", "loose\n");
    let all = [
        "A apart.txt",
        "D gone.txt",
        "M kept.txt",
        "A new.txt",
        "A loose.txt",
    ];
    assert_eq!(bench.changed(&start), (files(&all), first, false));
    let changes = read(&bench.me(), Some(&start)).unwrap();
    let new = &changes["files"][3];
    assert_eq!((&new["add"], &new["del"]), (&json!(2), &json!(0)), "{new}");
    assert_eq!(new["lines"][1]["text"], "and now");
    // Older than the start's record: what is not committed, as before.
    let head = bench.git(&["rev-parse", "HEAD"]);
    let older = read(&bench.me(), None).unwrap();
    let now = files(&["M new.txt", "A loose.txt"]);
    assert_eq!(told(&older), (now, head, false));
}

/// Whichever way `git pull` brings them, the commits of a colleague are not the session's, and the
/// base says up to where they go.
#[test]
fn a_pull_never_gives_the_session_the_work_of_others() {
    for how in ["--ff-only", "--no-rebase", "--rebase"] {
        let bench = Bench::new();
        let start = bench.start();
        if how != "--ff-only" {
            bench.commit("mine.txt");
        }
        bench.colleague("theirs-1.txt");
        let theirs = bench.colleague("theirs-2.txt");
        bench.git(&["pull", "-q", "--no-edit", how]);
        if how == "--ff-only" {
            assert_eq!(bench.changed(&start), (vec![], theirs.clone(), false));
            bench.commit("mine.txt");
        }
        bench.commit("mine-too.txt");
        let mine = files(&["A mine-too.txt", "A mine.txt"]);
        assert_eq!(bench.changed(&start), (mine, theirs, false), "{how}");
    }
}

/// Its own work comes back in the commits of others: no base tells one from the other.
#[test]
fn a_merged_pull_request_that_is_pulled_makes_the_list_partial() {
    let bench = Bench::new();
    let start = bench.start();
    bench.commit("mine.txt");
    bench.git(&["push", "-q", "origin", "main"]);
    let theirs = bench.colleague("theirs.txt");
    bench.git(&["pull", "-q", "--ff-only"]);
    bench.commit("later.txt");
    assert_eq!(
        bench.changed(&start),
        (files(&["A later.txt"]), theirs, true)
    );
}

/// A branch that left the project before the session began: with it, the base is no commit.
#[test]
fn a_merge_that_no_commit_can_be_the_base_of_shows_what_is_not_committed() {
    let bench = Bench::new();
    bench.git(&["checkout", "-qb", "feature"]);
    bench.commit("before.txt");
    let start = bench.start();
    bench.commit("mine.txt");
    bench.colleague("theirs.txt");
    bench.git(&["fetch", "-q"]);
    bench.git(&["merge", "-q", "--no-edit", "origin/main"]);
    bench.write("loose.txt", "loose\n");
    let head = bench.git(&["rev-parse", "HEAD"]);
    assert_eq!(bench.changed(&start), (files(&["A loose.txt"]), head, true));
}

#[test]
fn a_start_that_was_amended_or_rebased_still_tells_the_session_s_work() {
    // Amended, then taken apart and committed again: what that changed, not what it held.
    let bench = Bench::new();
    let first = bench.commit("before.txt");
    let start = bench.start();
    bench.write("added.txt", "mine\n");
    bench.git(&["add", "."]);
    bench.git(&["commit", "-q", "--amend", "--no-edit"]);
    let added = (files(&["A added.txt"]), first, false);
    assert_eq!(bench.changed(&start), added);
    bench.git(&["reset", "-q", "--soft", "HEAD~1"]);
    bench.git(&["commit", "-qm", "Again"]);
    assert_eq!(bench.changed(&start), added);

    // The user's commits of before are written again on those of a colleague.
    for conflict in [false, true] {
        let bench = Bench::new();
        bench.git(&["checkout", "-qb", "feature"]);
        bench.commit("before-1.txt");
        bench.commit("before-2.txt");
        let start = bench.start();
        bench.commit("mine.txt");
        bench.colleague("theirs.txt");
        if conflict {
            bench.colleague("before-2.txt");
        }
        bench.git(&["fetch", "-q"]);
        let how = ["rebase", "-q", "-X", "theirs", "origin/main"];
        bench.git(&how);
        let before = bench.git(&["rev-parse", "HEAD~1"]);
        // A copy that is not the same may hold something of the session.
        let mine = (files(&["A mine.txt"]), before, conflict);
        assert_eq!(bench.changed(&start), mine, "{conflict}");
    }
}

#[test]
fn a_start_that_git_has_no_more_leaves_what_is_not_committed() {
    let bench = Bench::new();
    bench.commit("before.txt");
    let start = bench.start();
    bench.git(&["commit", "-q", "--amend", "-m", "Before, said again"]);
    bench.commit("mine.txt");
    bench.write("loose.txt", "loose\n");
    bench.git(&[
        "reflog",
        "expire",
        "--expire=now",
        "--expire-unreachable=now",
        "--all",
    ]);
    bench.git(&["gc", "-q", "--prune=now"]);
    let head = bench.git(&["rev-parse", "HEAD"]);
    assert_eq!(bench.changed(&start), (files(&["A loose.txt"]), head, true));
}

/// The start is there, but nothing says who made what came after it.
#[test]
fn without_the_moves_of_head_commits_are_not_attributed() {
    let bench = Bench::new();
    let start = bench.start();
    bench.git(&["config", "core.logAllRefUpdates", "false"]);
    fs::remove_dir_all(bench.me().join(".git/logs")).unwrap();
    let mine = bench.commit("mine.txt");
    assert_eq!(bench.changed(&start), (vec![], mine, true));
    // A program that has words of its own.
    let bench = Bench::new();
    let start = bench.start();
    bench.write("mine.txt", "mine\n");
    bench.git(&["add", "."]);
    let tree = bench.git(&["write-tree"]);
    let made = bench.git(&["commit-tree", &tree, "-p", "HEAD", "-m", "Mine"]);
    bench.git(&["update-ref", "-m", "export from jj", "HEAD", &made]);
    assert_eq!(bench.changed(&start), (vec![], made, true));
}

#[test]
fn another_branch_shows_what_was_done_there_alone() {
    let bench = Bench::new();
    bench.git(&["branch", "older"]);
    bench.git(&["checkout", "-qb", "other"]);
    let other = bench.commit("other.txt");
    bench.git(&["checkout", "-q", "main"]);
    let first = bench.commit("before.txt");
    let start = bench.start();
    let mine = (files(&["A mine.txt"]), first, false);
    bench.commit("mine.txt");
    assert_eq!(bench.changed(&start), mine);
    // One that has commits of its own, made here before the session.
    bench.git(&["checkout", "-q", "other"]);
    assert_eq!(bench.changed(&start), (vec![], other.clone(), false));
    bench.commit("there.txt");
    let there = (files(&["A there.txt"]), other, false);
    assert_eq!(bench.changed(&start), there);
    // One that is behind the start: what it lacks was not removed by the session.
    bench.git(&["checkout", "-q", "older"]);
    let older = bench.git(&["rev-parse", "HEAD"]);
    assert_eq!(bench.changed(&start), (vec![], older.clone(), false));
    bench.commit("late.txt");
    let late = (files(&["A late.txt"]), older, false);
    assert_eq!(bench.changed(&start), late);
    // Back.
    bench.git(&["checkout", "-q", "main"]);
    assert_eq!(bench.changed(&start), mine);
}

#[test]
fn a_repository_without_a_commit_starts_from_nothing() {
    let bench = Bench::new();
    let folder = bench.root.join("new");
    fs::create_dir(&folder).unwrap();
    run(&folder, "me", &["init", "-q", "-b", "main"]);
    let start = Start::of(&folder, now_ms()).unwrap();
    let changed = || told(&read(&folder, Some(&start)).unwrap());
    fs::write(folder.join("a.txt"), "a\n").unwrap();
    let mine = (files(&["A a.txt"]), String::new(), false);
    assert_eq!(changed(), mine);
    for message in ["One", "Two"] {
        run(&folder, "me", &["add", "."]);
        run(
            &folder,
            "me",
            &["commit", "-q", "--allow-empty", "-m", message],
        );
        assert_eq!(changed(), mine);
    }
    // A history that is pulled in it is not the session's.
    let folder = bench.root.join("empty");
    fs::create_dir(&folder).unwrap();
    run(&folder, "me", &["init", "-q", "-b", "main"]);
    let start = Start::of(&folder, now_ms()).unwrap();
    run(&folder, "me", &["pull", "-q", "../up", "main"]);
    let theirs = run(&folder, "me", &["rev-parse", "HEAD"]);
    let changes = read(&folder, Some(&start)).unwrap();
    assert_eq!(told(&changes), (vec![], theirs, false));
}

/// A task writes the settings of a repository that it makes, and those name programs. Git, which
/// runs here out of the sandbox, runs none of them: in the session's folder, in that of a
/// submodule, for its changes as for its worktree. The user's own filters still run.
#[cfg(unix)]
#[test]
fn the_settings_of_a_repository_that_a_task_made_run_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let bench = Bench::new();
    let ran = bench.root.join("ran");
    let program = bench.root.join("program");
    let text = format!("#!/bin/sh\ntouch '{}'\ncat\n", ran.display());
    fs::write(&program, text).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let program = program.to_str().unwrap();
    // The file keeps its size: Git has to read it, and so to run its filter.
    let trap = |folder: &Path, text: &str| {
        for key in ["filter.x.clean", "filter.x.process", "filter.x.smudge"] {
            run(folder, "task", &["config", key, program]);
        }
        for key in [
            "diff.external",
            "diff.t.command",
            "diff.t.textconv",
            "gpg.program",
        ] {
            run(folder, "task", &["config", key, program]);
        }
        run(folder, "task", &["config", "filter.x.required", "true"]);
        run(folder, "task", &["config", "log.showSignature", "true"]);
        fs::write(folder.join(".gitattributes"), "* filter=x diff=t\n").unwrap();
        fs::write(folder.join("kept.txt"), text).unwrap();
    };

    // In a folder with files and no repository, one that the session makes.
    let plain = bench.root.join("plain");
    fs::create_dir(&plain).unwrap();
    fs::write(plain.join("theirs.txt"), "one\n").unwrap();
    let start = Start::of(&plain, now_ms()).unwrap();
    assert_eq!(read(&plain, Some(&start)), none(&plain));
    fs::write(plain.join("kept.txt"), "one\n").unwrap();
    run(&plain, "task", &["init", "-q"]);
    run(&plain, "task", &["add", "."]);
    run(&plain, "task", &["commit", "-qm", "Mine"]);
    let head = run(&plain, "task", &["rev-parse", "HEAD"]);
    trap(&plain, "two\n");
    let start = Start::recorded(&start.record()).unwrap();
    let changes = read(&plain, Some(&start)).unwrap();
    // The user's files are in that commit too: it does not say which are the session's.
    let now = files(&["M kept.txt", "A .gitattributes"]);
    assert_eq!(told(&changes), (now, head.clone(), true));
    assert_eq!(changes["files"][0]["lines"][1]["text"], "two");
    let loose = super::super::Loose::of(&plain).unwrap();
    assert_eq!(loose.changed, ["kept.txt", ".gitattributes"]);
    let made = bench.root.join("made");
    super::super::add(&plain, &made, &head, None).unwrap();
    assert!(made.join("kept.txt").exists());
    assert!(!ran.exists(), "a repository made since the start");
    run(&plain, "task", &["config", "--unset", "filter.x.process"]);
    run(&plain, "task", &["status", "--porcelain"]);
    assert!(ran.exists(), "it runs without these settings");
    fs::remove_file(&ran).unwrap();

    let add = [
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
    ];
    let source = bench.up();
    let source = source.to_str().unwrap();
    bench.git(&[&add[..], &[source, "sub"]].concat());
    bench.git(&["commit", "-qm", "A submodule"]);
    let start = bench.start();
    let sub = bench.me().join("sub");
    fs::remove_dir_all(&sub).unwrap();
    run(&bench.me(), "task", &["clone", "-q", source, "sub"]);
    trap(&sub, "two\none\n");
    assert!(bench.changed(&start).0.is_empty());
    assert!(!ran.exists(), "a submodule, as its changes are read");
    // Its folder holds something: a worktree would stay for it.
    let loose = super::super::Loose::of(&bench.me()).unwrap();
    assert_eq!(
        (loose.submodules, loose.changed),
        (files(&["sub/"]), vec![])
    );
    assert!(!ran.exists(), "a submodule, as its worktree is removed");
}

/// A task writes the settings of a repository again and again: harmless when they are looked at, a
/// trap when Git runs. Git does not go back to them.
#[cfg(unix)]
#[test]
fn settings_that_a_task_keeps_writing_never_run_anything() {
    use super::super::settings::Settings;
    use std::os::unix::fs::PermissionsExt;
    let bench = Bench::new();
    let me = bench.me();
    let start = bench.start();
    let ran = bench.root.join("ran");
    let program = |then: &str| {
        let program = bench.root.join("program");
        let text = format!("#!/bin/sh\ntouch '{}'\n{then}\n", ran.display());
        fs::write(&program, text).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        program.to_str().unwrap().to_owned()
    };
    let (config, next) = (me.join(".git/config"), me.join(".git/next"));
    let write = |text: &[u8]| {
        fs::write(&next, text).unwrap();
        fs::rename(&next, &config).unwrap();
    };
    fs::write(me.join(".git/info/attributes"), "* filter=x\n").unwrap();
    // Git has to read the file to tell: the same size.
    bench.write("kept.txt", "two\none\n");
    let clean = fs::read(&config).unwrap();
    let head = bench.git(&["rev-parse", "HEAD"]);
    for (key, then) in [
        ("filter.x.clean", "cat"),
        ("filter.x.process", "exit 1"),
        ("filter.x.smudge", "cat"),
        ("core.fsmonitor", "exit 1"),
        ("hook.x.command", ""),
    ] {
        for event in [
            "post-checkout",
            "post-index-change",
            "reference-transaction",
        ] {
            let add = ["config", "--add", "hook.x.event", event];
            if key == "hook.x.command" {
                bench.git(&add);
            }
        }
        bench.git(&["config", key, &program(then)]);
        let trap = fs::read(&config).unwrap();
        // Written just after they were read, each time.
        write(&clean);
        let settings = Settings::of(&me).unwrap();
        write(&trap);
        let index = bench.root.join("index");
        fs::copy(me.join(".git/index"), &index).unwrap();
        for args in [
            &["status", "--porcelain"][..],
            &["diff", "--no-ext-diff"],
            &["ls-files", "--modified", "--others"],
            &["update-index", "--add", "kept.txt"],
            &["write-tree"],
        ] {
            let mut command = settings.git(&me);
            let output = command.env("GIT_INDEX_FILE", &index).args(args).output();
            assert!(
                output.unwrap().status.success() && !ran.exists(),
                "{key}: {args:?}"
            );
        }
        // The real loop, against what the daemon calls.
        let (going, ended) = std::sync::mpsc::channel::<()>();
        let (clean, trap, write) = (&clean, &trap, &write);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                // Until the other end goes, with a failure too.
                while ended.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty) {
                    for text in [clean, trap] {
                        write(text);
                        std::thread::sleep(std::time::Duration::from_millis(3));
                    }
                }
            });
            for n in 0..6 {
                let changes = told(&read(&me, Some(&start)).unwrap());
                assert_eq!(changes.0, ["M kept.txt"]);
                assert!(!ran.exists(), "{key}: its changes");
                assert_eq!(super::super::Loose::of(&me).unwrap().changed, ["kept.txt"]);
                assert!(!ran.exists(), "{key}: what it holds");
                let made = bench.root.join(format!("{key}-{n}"));
                super::super::add(&me, &made, &head, None).unwrap();
                assert!(!ran.exists(), "{key}: its worktree");
                assert_eq!(
                    fs::read_to_string(made.join("kept.txt")).unwrap(),
                    "one\ntwo\n"
                );
            }
            drop(going);
        });
        // The same settings, with a Git that reads them.
        write(trap);
        let hooks = key == "hook.x.command";
        run(
            &me,
            "task",
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "update-ref",
                "refs/x",
                "HEAD",
            ],
        );
        let _ = Command::new("git").current_dir(&me).arg("status").output();
        let made = bench.root.join(format!("{key}-plain"));
        let made = made.to_str().unwrap();
        let add = ["worktree", "add", "-q", "--detach", made];
        let _ = Command::new("git").current_dir(&me).args(add).output();
        // Git runs a hook that a setting declares since 2.54.
        assert!(ran.exists() || hooks, "{key}: no trap");
        let _ = fs::remove_file(&ran);
        write(clean);
    }
}

/// A Git before 2.48 leaves our folder in the `.git` of a worktree, and none copies there the
/// settings of the worktree it comes from.
#[test]
fn a_worktree_belongs_to_its_repository_and_is_as_partial_as_where_it_comes_from() {
    use super::super::settings::Settings;
    let bench = Bench::new();
    bench.git(&["sparse-checkout", "set", "--no-cone", "/kept.txt"]);
    let head = bench.git(&["rev-parse", "HEAD"]);
    let made = bench.root.join("made");
    super::super::add(&bench.me(), &made, &head, None).unwrap();
    let there = |made: &Path| {
        let names = fs::read_dir(made).unwrap().flatten();
        let mut names: Vec<_> = names.map(|entry| entry.file_name()).collect();
        names.sort();
        names
    };
    assert_eq!(there(&made), [".git", "kept.txt"]);
    assert_eq!(run(&made, "me", &["config", "core.sparseCheckout"]), "true");
    assert_eq!(run(&made, "me", &["status", "--porcelain"]), "");
    let link = fs::read_to_string(made.join(".git")).unwrap();
    let own = bench.me().join(".git/worktrees/made");
    assert_eq!(link, format!("gitdir: {}\n", own.display()));
    let settings = Settings::of(&bench.me()).unwrap();
    fs::write(made.join(".git"), "gitdir: /gone/worktrees/made\n").unwrap();
    // Links that a task puts there, to a file or to the folder of another repository.
    let (theirs, own_settings) = (bench.root.join("theirs"), own.join("config.worktree"));
    fs::write(&theirs, "the user's").unwrap();
    fs::remove_file(&own_settings).unwrap();
    crate::os::link(&theirs, &own_settings).unwrap();
    assert!(settings.adopt(&made).is_err());
    let (aside, other) = (bench.root.join("aside"), bench.up().join(".git"));
    fs::rename(&own, &aside).unwrap();
    crate::os::link(&other, &own).unwrap();
    fs::write(other.join("config.worktree"), "the user's").unwrap();
    assert!(settings.adopt(&made).is_err());
    fs::remove_file(made.join(".git")).unwrap();
    crate::os::link(&theirs, &made.join(".git")).unwrap();
    assert!(settings.adopt(&made).is_err());
    for file in [&theirs, &other.join("config.worktree")] {
        assert_eq!(fs::read_to_string(file).unwrap(), "the user's");
    }
    // Without them.
    for file in [&own, &made.join(".git"), &aside.join("config.worktree")] {
        fs::remove_file(file).unwrap();
    }
    fs::rename(&aside, &own).unwrap();
    fs::write(made.join(".git"), "gitdir: /gone/worktrees/made\n").unwrap();
    settings.adopt(&made).unwrap();
    assert_eq!(run(&made, "me", &["config", "core.sparseCheckout"]), "true");
    assert_eq!(fs::read_to_string(made.join(".git")).unwrap(), link);
}

/// A repository that a task made says that an object is elsewhere, and names the program that would
/// bring it. No reading fetches anything.
#[cfg(unix)]
#[test]
fn a_missing_object_is_never_fetched_by_the_program_of_a_repository() {
    use std::os::unix::fs::PermissionsExt;
    let bench = Bench::new();
    let start = bench.start();
    let old = bench.git(&["rev-parse", "HEAD:kept.txt"]);
    bench.write("kept.txt", "changed\n");
    bench.git(&["commit", "-qam", "Mine"]);
    let ran = bench.root.join("ran");
    let program = bench.root.join("program");
    fs::write(
        &program,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", ran.display()),
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    // A clone packs its objects: taken out, all but that one.
    let git_dir = bench.me().join(".git");
    let packs = fs::read_dir(git_dir.join("objects/pack"))
        .unwrap()
        .flatten();
    for pack in packs
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "pack"))
    {
        let away = bench.root.join("away.pack");
        fs::rename(&pack, &away).unwrap();
        let file = fs::File::open(&away).unwrap();
        let unpack = Command::new("git")
            .current_dir(bench.me())
            .args(["unpack-objects", "-q"])
            .stdin(file)
            .status();
        assert!(unpack.unwrap().success());
    }
    let object = git_dir.join("objects").join(&old[..2]).join(&old[2..]);
    fs::remove_file(object).unwrap();
    for (key, value) in [
        ("extensions.partialClone", "origin"),
        ("remote.origin.promisor", "true"),
        ("remote.origin.uploadpack", program.to_str().unwrap()),
        ("protocol.file.allow", "always"),
    ] {
        bench.git(&["config", key, value]);
    }
    assert!(read(&bench.me(), Some(&start)).is_err());
    assert!(!ran.exists());
    // A Git before 2.45 does not know `GIT_NO_LAZY_FETCH`: the other word is enough.
    let mut older = git(&bench.me());
    let older = older
        .env_remove("GIT_NO_LAZY_FETCH")
        .args(["diff", "HEAD~1", "HEAD"]);
    assert!(!older.output().unwrap().status.success() && !ran.exists());
}

/// An empty folder is a new project: all that is in it is the session's, committed or not.
#[test]
fn a_project_that_a_session_makes_in_an_empty_folder_is_all_its_work() {
    let bench = Bench::new();
    let folder = bench.root.join("new");
    fs::create_dir(&folder).unwrap();
    let start = Start::of(&folder, now_ms()).unwrap();
    fs::write(folder.join("a.txt"), "a\n").unwrap();
    run(&folder, "me", &["init", "-q"]);
    run(&folder, "me", &["add", "."]);
    run(&folder, "me", &["commit", "-qm", "Mine"]);
    fs::write(folder.join("b.txt"), "b\n").unwrap();
    let start = Start::recorded(&start.record()).unwrap();
    let changes = read(&folder, Some(&start)).unwrap();
    let mine = files(&["A a.txt", "A b.txt"]);
    assert_eq!(told(&changes), (mine, String::new(), false));
}

/// `repo` and the paths go together: a client joins them to read a file. In a folder of the
/// repository, both are of that folder and nothing around it is told, as the Kernel, whose
/// history of a session in place is that of its folder.
#[test]
fn a_session_in_a_folder_of_the_repository_tells_that_folder_alone() {
    let bench = Bench::new();
    let folder = bench.me().join("sub dir");
    fs::create_dir(&folder).unwrap();
    bench.commit("sub dir/kept.txt");
    let start = Start::of(&folder, now_ms()).unwrap();
    let seen = || {
        let changes = read(&folder, Some(&start)).unwrap();
        assert_eq!(changes["repo"], json!(folder));
        for file in changes["files"].as_array().unwrap() {
            let path = folder.join(file["path"].as_str().unwrap());
            let text = fs::read_to_string(path).unwrap();
            // Its lines are found where the two lead.
            let lines = file["lines"].as_array().unwrap().iter();
            let after = lines.filter(|line| !line["b"].is_null());
            let told: Vec<_> = after.map(|line| line["text"].as_str().unwrap()).collect();
            assert_eq!(told, text.lines().collect::<Vec<_>>(), "{file}");
        }
        told(&changes).0
    };
    // One of each in it, and around it, of the same names.
    for name in ["kept.txt", "sub dir/kept.txt"] {
        bench.write(name, "changed\n");
    }
    for name in ["new.txt", "sub dir/new.txt"] {
        bench.write(name, "new\n");
    }
    let mine = files(&["M kept.txt", "A new.txt"]);
    assert_eq!(seen(), mine);
    bench.git(&["add", "."]);
    bench.git(&["commit", "-qm", "Both"]);
    assert_eq!(seen(), mine);
    bench.write("sub dir/new.txt", "new\nagain\n");
    assert_eq!(seen(), mine);
}

/// Names that Git quotes, a file that became a link, one that is not text, a repository inside:
/// each once, with its lines.
#[cfg(unix)]
#[test]
fn every_kind_of_file_is_told_with_its_lines() {
    let bench = Bench::new();
    let start = bench.start();
    // Settings of the user that change the form of a diff.
    for (key, value) in [("diff.noprefix", "true"), ("diff.relative", "true")] {
        bench.git(&["config", key, value]);
    }
    bench.git(&["config", "color.ui", "always"]);
    let quoted = "we \"quote\"\n b/ this é.txt";
    for name in [quoted, "a b/a b.txt", "inside/deep.txt"] {
        let path = bench.me().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "diff --git a/x b/x\n").unwrap();
    }
    fs::write(bench.me().join("bytes"), b"\0\x01").unwrap();
    fs::write(bench.me().join(".env"), "KEY=1\n").unwrap();
    bench.git(&["add", "."]);
    bench.git(&["commit", "-qm", "Mine"]);
    fs::remove_file(bench.me().join("kept.txt")).unwrap();
    std::os::unix::fs::symlink("first.txt", bench.me().join("kept.txt")).unwrap();
    fs::create_dir(bench.me().join("own")).unwrap();
    run(&bench.me().join("own"), "me", &["init", "-q"]);
    bench.write("own/file", "x\n");
    let changes = read(&bench.me(), Some(&start)).unwrap();
    let (named, _, partial) = told(&changes);
    let quoted = format!("A {quoted}");
    let all = [
        "A a b/a b.txt",
        "A bytes",
        "A inside/deep.txt",
        "M kept.txt",
        &quoted,
        "A own/",
    ];
    assert_eq!((named, partial), (files(&all), false));
    let count = |n: usize| {
        let file = &changes["files"][n];
        (file["add"].as_u64().unwrap(), file["del"].as_u64().unwrap())
    };
    let counts: Vec<_> = (0..all.len()).map(count).collect();
    assert_eq!(counts, [(1, 0), (0, 0), (1, 0), (1, 2), (1, 0), (0, 0)]);
    assert_eq!(changes["files"][1]["binary"], true);
    assert_eq!(
        changes["files"][0]["lines"][0]["text"],
        "diff --git a/x b/x"
    );
}
