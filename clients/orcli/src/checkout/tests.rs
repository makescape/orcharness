//! Each program that a repository names leaves a mark: orcli starts none.
use super::*;

struct Bench {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ran: PathBuf,
}

/// Plain git, as the user or an agent runs it.
fn run(dir: &Path, args: &[&str]) {
    let done = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}: {done:?}");
}

/// Another text of the same size: git has to read the file.
fn write(repo: &Path, text: &str) {
    fs::write(repo.join("f.zz"), text).unwrap();
}

impl Bench {
    /// `project`, with the submodule `lib`.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        for name in ["library", "project"] {
            let repo = root.join(name);
            fs::create_dir(&repo).unwrap();
            run(&repo, &["init", "-q", "-b", "main"]);
            write(&repo, "aaaa\n");
            run(&repo, &["add", "."]);
            run(&repo, &["commit", "-qm", "first"]);
        }
        let project = root.join("project");
        run(
            &project,
            &["submodule", "--quiet", "add", "../library", "lib"],
        );
        run(&project, &["commit", "-qm", "submodule"]);
        let ran = root.join("ran");
        Self {
            _dir: dir,
            root: project,
            ran,
        }
    }

    /// What an agent writes in the settings of `repo`.
    fn arm(&self, repo: &Path) {
        let program = format!("touch '{}'; cat", self.ran.display());
        run(repo, &["config", "core.fsmonitor", &program]);
        run(repo, &["config", "filter.own.clean", &program]);
        run(repo, &["config", "filter.own.process", &program]);
        run(repo, &["config", "hook.own.command", &program]);
        run(repo, &["config", "hook.own.event", "post-index-change"]);
        let git_dir = said(git(repo).args(["rev-parse", "--absolute-git-dir"]).output());
        let git_dir = String::from_utf8(git_dir.unwrap().stdout).unwrap();
        let info = Path::new(git_dir.trim()).join("info");
        fs::create_dir_all(&info).unwrap();
        fs::write(info.join("attributes"), "* filter=own\n").unwrap();
    }

    #[track_caller]
    fn found(&self) -> (bool, Vec<String>) {
        let found = uncommitted(&self.root).unwrap();
        assert!(!self.ran.exists(), "a program of the repository ran");
        (found.here, found.submodules)
    }
}

#[test]
fn what_is_uncommitted_is_found_without_running_what_the_repository_names() {
    let bench = Bench::new();
    let (root, lib) = (bench.root.clone(), bench.root.join("lib"));
    bench.arm(&root);
    bench.arm(&lib);
    write(&root, "bbbb\n");
    write(&lib, "bbbb\n");
    // The checks see the trap.
    let trapped = Command::new("git")
        .arg("-C")
        .arg(&root)
        .arg("status")
        .output();
    assert!(trapped.unwrap().status.success() && bench.ran.exists());
    fs::remove_file(&bench.ran).unwrap();

    write(&root, "bbbb\n");
    write(&lib, "bbbb\n");
    assert_eq!(bench.found(), (true, vec!["lib".into()]));
    write(&root, "aaaa\n");
    assert_eq!(
        bench.found(),
        (false, vec!["lib".into()]),
        "in the submodule alone"
    );
    write(&lib, "aaaa\n");
    assert_eq!(bench.found(), (false, vec![]));
    fs::write(lib.join("new"), "").unwrap();
    assert_eq!(bench.found(), (false, vec!["lib".into()]));
    fs::remove_file(lib.join("new")).unwrap();
    // Files of a submodule whose repository is gone: not known to be committed.
    fs::remove_file(lib.join(".git")).unwrap();
    assert_eq!(bench.found(), (false, vec!["lib".into()]));
}

/// Written between the first command and the last: nothing of the settings is read again.
#[test]
fn settings_written_meanwhile_name_nothing_git_runs() {
    let bench = Bench::new();
    let own = Own::of(&bench.root).unwrap();
    bench.arm(&bench.root);
    write(&bench.root, "bbbb\n");
    let status = said(
        own.git(&bench.root)
            .args(["status", "--porcelain"])
            .output(),
    )
    .unwrap();
    assert!(!bench.ran.exists());
    assert_eq!(status.stdout, b" M f.zz\n");
}

#[test]
fn the_index_and_the_rules_of_the_checkout_count() {
    let bench = Bench::new();
    let root = &bench.root;
    fs::write(root.join("staged"), "x").unwrap();
    run(root, &["add", "staged"]);
    assert!(bench.found().0, "a file only staged");
    run(root, &["commit", "-qm", "staged"]);
    fs::write(root.join("own.log"), "x").unwrap();
    assert!(bench.found().0, "an untracked file");
    fs::write(root.join(".git/info/exclude"), "*.log\n").unwrap();
    assert!(!bench.found().0, "one the repository ignores");
    fs::remove_file(root.join("staged")).unwrap();
    assert!(bench.found().0, "a file that is gone");
    run(root, &["checkout", "-q", "--", "staged"]);
    run(root, &["update-index", "--split-index"]);
    assert!(!bench.found().0, "an index in two parts");
    // A linked worktree, then a repository without a commit.
    let linked = root.with_file_name("linked");
    run(
        root,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
        ],
    );
    assert_eq!(uncommitted(&linked).unwrap(), Uncommitted::default());
    fs::write(linked.join("staged"), "y").unwrap();
    assert!(uncommitted(&linked).unwrap().here);
    let new = root.with_file_name("new");
    fs::create_dir(&new).unwrap();
    run(&new, &["init", "-q"]);
    assert_eq!(uncommitted(&new).unwrap(), Uncommitted::default());
    fs::write(new.join("a"), "").unwrap();
    assert!(uncommitted(&new).unwrap().here);
    assert!(uncommitted(&root.join("lib/..").join("lib")).is_ok());
    assert!(uncommitted(new.parent().unwrap()).is_err(), "no repository");
}
