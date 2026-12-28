//! One test per command that would enter a submodule: its settings name programs that leave a
//! mark, and git only runs them from there.
use super::*;
use crate::command::git_direct;
use crate::tests::init_repo;
use crate::worktree::{linked_git_dir, Worktree};
use crate::{ApplyError, CopyHolds, FileChange};
use std::process::Command;
use std::time::{Duration, SystemTime};

/// Plain git, as a cell or the user runs it.
fn run(dir: &Path, args: &[&str]) -> String {
    let done = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}: {done:?}");
    String::from_utf8(done.stdout).unwrap().trim().to_owned()
}

fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Another content for `f.zz`, of the same size and another date: git asks the filter whether
/// it changed.
fn change(module: &Path) {
    write(module, "bbbb\n");
}

fn write(module: &Path, text: &str) {
    let path = module.join("f.zz");
    std::fs::write(&path, text).unwrap();
    let long_ago = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(long_ago).unwrap();
}

struct Bench {
    dir: tempfile::TempDir,
    /// With the submodule `lib`, checked out.
    repo: PathBuf,
    ran: PathBuf,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let ran = dir.path().join("ran");
        let bench = Self { dir, repo, ran };
        bench.module(&bench.repo.join("lib"));
        run(&bench.repo, &["add", "lib"]);
        run(&bench.repo, &["commit", "-q", "-m", "with a submodule"]);
        bench
    }

    /// A repository at `folder`, with one commit.
    fn module(&self, folder: &Path) {
        std::fs::create_dir_all(folder).unwrap();
        run(folder, &["init", "-q", "-b", "main"]);
        std::fs::write(folder.join(".gitattributes"), "*.zz filter=zz\n").unwrap();
        std::fs::write(folder.join("f.zz"), "aaaa\n").unwrap();
        run(folder, &["add", "."]);
        run(folder, &["commit", "-q", "-m", "module"]);
    }

    /// What a cell then writes in its settings.
    fn arm(&self, module: &Path) {
        let program = format!("touch '{}'; cat", slashes(&self.ran));
        for key in ["filter.zz.clean", "filter.zz.smudge", "diff.external"] {
            run(module, &["config", key, &program]);
        }
    }

    /// The worktree of a task, its submodule cloned there and armed.
    fn worktree(&self) -> Worktree {
        let path = self.dir.path().join("wt");
        let worktree = Worktree::create(&self.repo, &path, "t-1", "HEAD").unwrap();
        let from = slashes(&self.repo.join("lib"));
        run(&worktree.path, &["clone", "-q", &from, "lib"]);
        self.arm(&worktree.path.join("lib"));
        worktree
    }

    fn index(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    #[track_caller]
    fn nothing_ran(&self) {
        assert!(
            !self.ran.exists(),
            "git followed the settings of the submodule"
        );
    }

    /// On the side, a commit of `repo` where `lib` is at a commit that shows another `f.zz`.
    fn moved(&self) -> String {
        let lib = self.repo.join("lib");
        write(&lib, "cccc\n");
        run(&lib, &["commit", "-qam", "next"]);
        run(&self.repo, &["add", "lib"]);
        run(&self.repo, &["commit", "-qm", "moved"]);
        let moved = run(&self.repo, &["rev-parse", "HEAD"]);
        run(&lib, &["reset", "-q", "--hard", "HEAD~1"]);
        run(&self.repo, &["reset", "-q", "--soft", "HEAD~1"]);
        run(&self.repo, &["reset", "-q"]);
        moved
    }
}

fn named(changes: &[FileChange]) -> Vec<(&str, &str)> {
    changes
        .iter()
        .map(|change| (change.status.as_str(), change.path.as_str()))
        .collect()
}

/// `git add -A`: every checkpoint and every snapshot.
#[test]
fn a_checkpoint_records_the_commit_of_a_submodule_without_entering_it() {
    let bench = Bench::new();
    let worktree = bench.worktree();
    let lib = worktree.path.join("lib");
    change(&lib);
    let checkpoint = worktree.checkpoint("turn 1", bench.dir.path()).unwrap();
    bench.nothing_ran();
    assert!(checkpoint.unchanged, "{:?}", checkpoint.changes);

    // A repository of the task's own: new to the first snapshot, known to the next.
    let index = bench.index("cells.index");
    let own = worktree.path.join("own");
    bench.module(&own);
    bench.arm(&own);
    worktree.snapshot(&index).unwrap();
    change(&own);
    worktree.snapshot(&index).unwrap();
    bench.nothing_ran();
    let off = ["-c", "filter.zz.clean=", "commit", "-qam", "own work"];
    for module in [&own, &lib] {
        run(module, &off);
    }
    let checkpoint = worktree.checkpoint("turn 2", bench.dir.path()).unwrap();
    bench.nothing_ran();
    assert_eq!(named(&checkpoint.changes), [("M", "lib"), ("A", "own")]);
    let recorded = |path: &str| {
        run(
            &bench.repo,
            &["rev-parse", &format!("{}:{path}", checkpoint.commit)],
        )
    };
    assert_eq!(recorded("lib"), run(&lib, &["rev-parse", "HEAD"]));
    assert_eq!(recorded("own"), run(&own, &["rev-parse", "HEAD"]));
}

/// The tree is the one `git add -A` gives, whatever took the place of a submodule.
#[cfg(unix)]
#[test]
fn a_snapshot_has_what_took_the_place_of_a_submodule() {
    type Shape = (&'static str, fn(&Path));
    let shapes: [Shape; 9] = [
        ("as it was", |_| {}),
        ("changed inside", |root| {
            write(&root.join("in/lib"), "zzzz\n")
        }),
        ("at another commit", |root| {
            let lib = root.join("in/lib");
            run(&lib, &["commit", "-q", "--allow-empty", "-m", "next"]);
        }),
        ("gone", |root| {
            std::fs::remove_dir_all(root.join("in/lib")).unwrap()
        }),
        ("empty", |root| {
            std::fs::remove_dir_all(root.join("in/lib")).unwrap();
            std::fs::create_dir(root.join("in/lib")).unwrap();
        }),
        ("no longer a repository", |root| {
            std::fs::remove_dir_all(root.join("in/lib/.git")).unwrap();
        }),
        ("a file", |root| {
            std::fs::remove_dir_all(root.join("in/lib")).unwrap();
            std::fs::write(root.join("in/lib"), "file\n").unwrap();
        }),
        ("a file above", |root| {
            std::fs::remove_dir_all(root.join("in")).unwrap();
            std::fs::write(root.join("in"), "file\n").unwrap();
        }),
        ("a link above", |root| {
            std::fs::rename(root.join("in"), root.join("moved")).unwrap();
            std::os::unix::fs::symlink("moved", root.join("in")).unwrap();
        }),
    ];
    for (shape, make) in shapes {
        let bench = Bench::new();
        let worktree =
            Worktree::create(&bench.repo, &bench.dir.path().join("wt"), "t-1", "HEAD").unwrap();
        for module in ["in/lib", "in/other", "é t\"é"] {
            bench.module(&worktree.path.join(module));
        }
        let index = bench.index("cells.index");
        worktree.snapshot(&index).unwrap();
        let expected = bench.index("expected.index");
        std::fs::copy(&index, &expected).unwrap();

        make(&worktree.path);
        std::fs::write(worktree.path.join("beside.txt"), "x\n").unwrap();
        let tree = worktree.snapshot(&index).unwrap();
        let env = [("GIT_INDEX_FILE", expected.as_os_str())];
        crate::command::git(&worktree.path, ["add", "-A"], &env).unwrap();
        let expected = crate::command::git(&worktree.path, ["write-tree"], &env).unwrap();
        assert_eq!(worktree.diff(&expected, &tree).unwrap(), vec![], "{shape}");
    }
}

/// `git diff` of the strict snapshot.
#[test]
fn a_strict_snapshot_refuses_a_changed_submodule_without_entering_it() {
    let bench = Bench::new();
    let worktree = bench.worktree();
    let lib = worktree.path.join("lib");
    let index = bench.index("verify.index");
    // Its content again, at another date: read, and the same.
    write(&lib, "aaaa\n");
    worktree.snapshot_strict(&index).unwrap();
    bench.nothing_ran();

    let refused = |what: &str| {
        let error = worktree.snapshot_strict(&index).unwrap_err().to_string();
        assert!(error.contains("submodule"), "{what}: {error}");
        bench.nothing_ran();
    };
    change(&lib);
    refused("a changed file");
    write(&lib, "aaaa\n");
    std::fs::write(lib.join("new.txt"), "x\n").unwrap();
    refused("an untracked file");
    std::fs::remove_file(lib.join("new.txt")).unwrap();
    worktree.snapshot_strict(&index).unwrap();
}

/// What makes a submodule count as changed, for all that uses it.
#[test]
fn a_submodule_is_unchanged_only_when_its_files_are_known_to_be_those_of_its_commit() {
    let bench = Bench::new();
    let lib = bench.repo.join("lib");
    let changed = || {
        let found = changed(&bench.repo, command(&bench.repo).unwrap(), &[]).unwrap();
        bench.nothing_ran();
        assert!(found.is_empty() || found == ["lib"], "{found:?}");
        !found.is_empty()
    };
    bench.arm(&lib);
    assert!(!changed());

    // One inside it, two levels down.
    let deep = lib.join("deep");
    bench.module(&deep);
    bench.module(&deep.join("er"));
    run(&deep, &["add", "er"]);
    run(&deep, &["commit", "-qm", "deeper"]);
    let off = ["-c", "filter.zz.clean="];
    run(&lib, &[&off[..], &["add", "deep"]].concat());
    run(&lib, &[&off[..], &["commit", "-qm", "deep"]].concat());
    assert!(changed(), "at another commit than the index says");
    run(&bench.repo, &[&off[..], &["add", "lib"]].concat());
    bench.arm(&deep.join("er"));
    assert!(!changed());
    change(&deep.join("er"));
    assert!(changed(), "a change two levels down");
    write(&deep.join("er"), "aaaa\n");
    assert!(!changed());

    // Its repository elsewhere, as `git submodule add` puts it, then nowhere.
    let elsewhere = bench.dir.path().join("elsewhere");
    std::fs::rename(lib.join(".git"), &elsewhere).unwrap();
    assert!(changed(), "files without a repository");
    let name = |target: &Path| {
        std::fs::write(lib.join(".git"), format!("gitdir: {}\n", slashes(target))).unwrap();
    };
    name(&elsewhere);
    assert!(!changed());
    name(&bench.dir.path().join("nowhere"));
    assert!(changed(), "a repository that is not there");
    // Another repository, without that commit.
    name(&deep.join(".git"));
    assert!(changed(), "a repository without its commit");
    name(&elsewhere);
    assert!(!changed());

    // Not checked out.
    std::fs::remove_dir_all(&lib).unwrap();
    assert!(!changed());
    std::fs::create_dir(&lib).unwrap();
    assert!(!changed());
}

/// `git status` of the inventory: what a release looks at.
#[test]
fn an_inventory_names_a_submodule_without_entering_it() {
    let bench = Bench::new();
    let worktree = bench.worktree();
    change(&worktree.path.join("lib"));
    let index = bench.index("inventory.index");
    let found = worktree
        .inventory(&worktree.base, &index, &|_| false)
        .unwrap();
    bench.nothing_ran();
    assert_eq!(found.submodules, ["lib"]);
}

/// `git status` of the retention.
#[test]
fn a_worktree_with_a_submodule_checked_out_is_not_clean_and_is_not_entered() {
    let bench = Bench::new();
    let worktree = bench.worktree();
    let clean = |name: &str| worktree.clean_at_checkpoint(&worktree.base, &bench.index(name));
    change(&worktree.path.join("lib"));
    assert!(!clean("changed").unwrap());
    bench.nothing_ran();
    // Its git dir goes with the folder: branches only it has would be lost.
    write(&worktree.path.join("lib"), "aaaa\n");
    assert!(!clean("checked out").unwrap());
    bench.nothing_ran();
    std::fs::remove_dir_all(worktree.path.join("lib")).unwrap();
    std::fs::create_dir(worktree.path.join("lib")).unwrap();
    assert!(clean("as made").unwrap());
    let admin = linked_git_dir(&bench.repo, &worktree.path).unwrap();
    std::fs::create_dir_all(admin.join("modules/lib")).unwrap();
    assert!(!clean("a git dir left").unwrap());
}

/// `git status` before a copy is removed.
#[test]
fn a_copy_with_a_submodule_checked_out_stays_and_is_not_entered() {
    let bench = Bench::new();
    let worktree = bench.worktree();
    change(&worktree.path.join("lib"));
    let removed = || crate::remove_copy(&bench.repo, &worktree.path, &worktree.base).unwrap();
    assert_eq!(removed(), Some(CopyHolds::Files(vec!["lib".into()])));
    bench.nothing_ran();
    write(&worktree.path.join("lib"), "aaaa\n");
    assert_eq!(removed(), Some(CopyHolds::Files(vec!["lib".into()])));
    std::fs::remove_dir_all(worktree.path.join("lib")).unwrap();
    std::fs::create_dir(worktree.path.join("lib")).unwrap();
    assert_eq!(removed(), None);
    assert!(!worktree.path.exists());
    bench.nothing_ran();
}

/// `git status` of the user's checkout before a change is applied there.
#[test]
fn a_change_of_a_submodule_with_work_in_it_is_refused_without_entering_it() {
    let bench = Bench::new();
    let (base, moved) = (run(&bench.repo, &["rev-parse", "HEAD"]), bench.moved());
    let lib = bench.repo.join("lib");
    bench.arm(&lib);
    write(&lib, "aaaa\n");
    crate::prepare_apply(&bench.repo, &base, &moved).unwrap();
    bench.nothing_ran();
    change(&lib);
    let refused = crate::prepare_apply(&bench.repo, &base, &moved).unwrap_err();
    assert!(
        matches!(&refused, ApplyError::Dirty(paths) if paths == &["lib"]),
        "{refused}"
    );
    bench.nothing_ran();
}

/// `git diff` that says which side of an interrupted apply the checkout is on.
#[test]
fn a_submodule_with_work_in_it_matches_no_image_and_is_not_entered() {
    let bench = Bench::new();
    let lib = bench.repo.join("lib");
    bench.arm(&lib);
    let matches = || {
        let found = crate::matches_apply_image(
            &bench.repo,
            &run(&bench.repo, &["rev-parse", "HEAD"]),
            &["lib".into()],
        );
        bench.nothing_ran();
        found.unwrap()
    };
    write(&lib, "aaaa\n");
    assert!(matches());
    change(&lib);
    assert!(!matches());
}

/// `git status` of the user's checkout before a replay.
#[test]
fn the_files_the_user_changed_include_a_submodule_without_entering_it() {
    let bench = Bench::new();
    let lib = bench.repo.join("lib");
    bench.arm(&lib);
    write(&lib, "aaaa\n");
    assert_eq!(
        crate::dirty_files(&bench.repo).unwrap(),
        Vec::<String>::new()
    );
    bench.nothing_ran();
    change(&lib);
    assert_eq!(crate::dirty_files(&bench.repo).unwrap(), ["lib"]);
    bench.nothing_ran();
}

/// `git rm --cached` of the folders a private history no longer keeps: it enters a submodule
/// whose repository is elsewhere.
#[test]
fn a_history_forgets_a_generated_folder_without_entering_a_submodule_there() {
    let bench = Bench::new();
    let history = bench.dir.path().join("history");
    let task = Worktree::in_place(&bench.repo, &history, "t-1").unwrap();
    let module = bench.repo.join("node_modules/pkg");
    bench.module(&module);
    let elsewhere = bench.dir.path().join("elsewhere");
    std::fs::rename(module.join(".git"), &elsewhere).unwrap();
    let link = format!("gitdir: {}\n", slashes(&elsewhere));
    std::fs::write(module.join(".git"), link).unwrap();
    // As a history made before the list has it.
    let commit = run(&module, &["rev-parse", "HEAD"]);
    let entry = format!("160000,{commit},node_modules/pkg");
    let git = |args: &[&str]| crate::command::git(&bench.repo, args, &[]).unwrap();
    git(&["update-index", "--add", "--cacheinfo", &entry]);
    bench.arm(&module);
    change(&module);
    Worktree::reopen_in_place(&bench.repo, &history, "t-1", &task.base).unwrap();
    bench.nothing_ran();
    assert_eq!(git(&["ls-files", "node_modules"]), "");
}

/// `git read-tree -u` where the user's settings have a checkout go down into submodules.
#[test]
fn a_restore_leaves_a_submodule_as_it_is() {
    let bench = Bench::new();
    run(&bench.repo, &["config", "submodule.recurse", "true"]);
    let url = slashes(&bench.repo.join("lib"));
    let declared = format!("[submodule \"lib\"]\n\tpath = lib\n\turl = {url}\n");
    std::fs::write(bench.repo.join(".gitmodules"), declared).unwrap();
    run(&bench.repo, &["add", ".gitmodules"]);
    run(&bench.repo, &["commit", "-qm", "declared"]);
    run(&bench.repo, &["config", "submodule.lib.active", "true"]);
    let worktree = bench.worktree();
    let lib = worktree.path.join("lib");
    let off = ["-c", "filter.zz.clean=", "-c", "filter.zz.smudge="];
    write(&lib, "cccc\n");
    run(&lib, &[&off[..], &["commit", "-qam", "next"]].concat());
    let next = run(&lib, &["rev-parse", "HEAD"]);
    let scratch = bench.dir.path();
    let backup = worktree.checkpoint("turn 1", scratch).unwrap();
    assert_eq!(named(&backup.changes), [("M", "lib")]);
    worktree
        .restore(&worktree.base, &backup.commit, "back", scratch)
        .unwrap();
    bench.nothing_ran();
    assert_eq!(run(&lib, &["rev-parse", "HEAD"]), next);
}

/// `git diff` of two commits where the settings ask for the changes inside submodules.
#[test]
fn a_diff_shows_the_commits_of_a_submodule_and_not_its_files() {
    let bench = Bench::new();
    let base = run(&bench.repo, &["rev-parse", "HEAD"]);
    let moved = bench.moved();
    bench.arm(&bench.repo.join("lib"));
    run(&bench.repo, &["config", "diff.submodule", "diff"]);
    let (_, patch, _) = crate::worker_diff_preview(&bench.repo, &base, &moved, 1 << 20).unwrap();
    bench.nothing_ran();
    assert!(patch.contains("+Subproject commit"), "{patch}");
    let args = ["diff", "--no-ext-diff", "--no-textconv", &base, &moved];
    let patch = crate::read_history(&bench.repo, None, &args).unwrap();
    bench.nothing_ran();
    assert!(patch.contains("+Subproject commit"), "{patch}");
}

/// The rest: what the harness runs in the user's repository around a submodule.
#[test]
fn the_other_commands_enter_no_submodule() {
    let bench = Bench::new();
    let lib = bench.repo.join("lib");
    bench.arm(&lib);
    change(&lib);
    let checkout = crate::Checkout::around(&bench.repo, &bench.repo)
        .unwrap()
        .unwrap();
    checkout.untracked().unwrap();
    let files = checkout
        .now(&[], &|_| false, "copy", bench.dir.path())
        .unwrap();
    let root = bench.dir.path().join("repo.worktrees/one");
    checkout.add(&root, &files.commit).unwrap();
    crate::files::list(&bench.repo).unwrap();
    crate::files::changed_since(&bench.repo, "HEAD").unwrap();
    let worktree = bench.worktree();
    change(&worktree.path.join("lib"));
    worktree.check_worker_snapshot_size().unwrap();
    worktree.untracked().unwrap();
    worktree.remove().unwrap();
    assert!(!worktree.path.exists());
    git_direct(&bench.repo, ["worktree", "prune"], &[]).unwrap();
    bench.nothing_ran();
}
