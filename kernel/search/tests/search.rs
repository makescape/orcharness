//! Phase 1 and phase 2 on real git worktrees. The rule checked throughout:
//! the index gives exactly the reply of a full scan, whatever the worktree
//! went through since the indexed commit.
use orcharness_kernel_search::index::Status;
use orcharness_kernel_search::{
    Engine, GrepRequest, IndexConfig, IndexOptions, IndexState, WorktreeSearch,
};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Deterministic pseudo-random words, so failures replay.
struct Words(u64);

impl Words {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn line(&mut self) -> String {
        const WORDS: [&str; 12] = [
            "spin_lock",
            "irqsave",
            "kmalloc",
            "return",
            "Deadlock",
            "probe",
            "struct",
            "nvme_submit",
            "écriture",
            "fn",
            "token_42",
            "EXPORT",
        ];
        (0..6)
            .map(|_| WORDS[(self.next() % 12) as usize])
            .collect::<Vec<_>>()
            .join(" ")
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    base: String,
    common: PathBuf,
    store: PathBuf,
    cookies: PathBuf,
}

fn fixture(files: usize) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src/deep")).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    let mut words = Words(7);
    for i in 0..files {
        let sub = if i % 3 == 0 { "src/deep" } else { "src" };
        let text: Vec<String> = (0..20).map(|_| words.line()).collect();
        std::fs::write(
            repo.join(format!("{sub}/f{i:03}.c")),
            text.join("\n") + "\n",
        )
        .unwrap();
    }
    std::fs::write(repo.join(".gitignore"), "build/\n*.log\n").unwrap();
    std::fs::write(repo.join("image.bin"), b"\x00spin_lock\x00").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let root = dir.path().join("wt");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            root.to_str().unwrap(),
            "HEAD",
        ],
    );
    let root = root.canonicalize().unwrap();
    let base = git(&root, &["rev-parse", "HEAD"]);
    let common = PathBuf::from(git(
        &root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ));
    Fixture {
        store: dir.path().join("data/index"),
        cookies: dir.path().join("data/index/cookies/t1"),
        _dir: dir,
        root,
        base,
        common,
    }
}

impl Fixture {
    fn search(&self, watch: bool, max_text_bytes: u64) -> WorktreeSearch {
        // Retry when parallel tests occupy the process-wide watcher start slot.
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut attempt = 0;
        loop {
            assert!(
                !watch || Instant::now() < deadline,
                "watcher did not start within 30 seconds"
            );
            let search = WorktreeSearch::with_index(
                &self.root,
                IndexOptions {
                    config: IndexConfig {
                        store: self.store.clone(),
                        max_text_bytes,
                    },
                    common_dir: self.common.clone(),
                    base: self.base.clone(),
                    // A timed-out start can finish late and remove its cookie directory.
                    cookies: watch.then(|| self.cookies.join(attempt.to_string())),
                },
            );
            if !watch || search.watching() {
                return search;
            }
            drop(search);
            attempt += 1;
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn ready(&self, watch: bool) -> WorktreeSearch {
        let search = self.search(watch, u64::MAX);
        assert!(matches!(
            search.wait_for_index(Duration::from_secs(60)),
            Some(Status::Ready(_))
        ));
        search
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

fn request(pattern: &str, f: impl FnOnce(&mut GrepRequest)) -> GrepRequest {
    let mut request = GrepRequest::new(pattern);
    request.max_results = 1000;
    f(&mut request);
    request
}

fn requests() -> Vec<GrepRequest> {
    vec![
        request("nvme_submit", |_| {}),
        request("spin_lock.*irqsave", |_| {}),
        request("kmalloc|EXPORT", |r| r.path = Some("src/deep".into())),
        request("", |r| r.path = Some("src/deep".into())),
        request("deadlock", |r| r.ignore_case = true),
        request("token_42", |r| r.whole_word = true),
        request("fresh_marker_[0-9]+", |_| {}),
        request("écriture", |r| {
            r.include = vec!["*.c".into(), "*.md".into()]
        }),
        request(r"\w+_\d+", |r| r.exclude = vec!["f00*.c".into()]),
        request("struct", |r| {
            r.max_results = 7;
            r.before = 1;
            r.after = 2;
        }),
    ]
}

/// Index and scan agree on every request; the index is the engine used.
/// Returns how many replies took their changed files from FSEvents.
fn agree(search: &WorktreeSearch, step: &str) -> usize {
    let mut from_watch = 0;
    for request in requests() {
        let indexed = search.grep(&request).unwrap();
        let scanned = search.grep_scan(&request).unwrap();
        assert_eq!(
            indexed.stats.engine,
            Engine::Index,
            "{step}: {:?}",
            indexed.stats.index
        );
        assert_eq!(scanned.stats.engine, Engine::Scan);
        assert_eq!(
            (&indexed.matches, indexed.lines, indexed.limit_hit),
            (&scanned.matches, scanned.lines, scanned.limit_hit),
            "{step}: {}",
            request.pattern
        );
        if let IndexState::Ready {
            changes_from: "watch",
            ..
        } = indexed.stats.index
        {
            from_watch += 1;
        }
    }
    from_watch
}

#[test]
fn the_index_and_scan_both_find_anchored_lines_in_untracked_files() {
    let f = fixture(3);
    let search = f.ready(false);
    f.write("sillon.txt", "LIN\nCHANVRE\n");
    f.write("autre.txt", "CHANVRE\n");
    for q in [
        request("^CHANVRE$", |r| r.include = vec!["sillon.txt".into()]),
        request("^CHANVRE$", |r| r.path = Some("sillon.txt".into())),
    ] {
        let indexed = search.grep(&q).unwrap();
        let scanned = search.grep_scan(&q).unwrap();
        assert_eq!(indexed.stats.engine, Engine::Index);
        assert_eq!(indexed.matches, scanned.matches);
        assert_eq!(indexed.lines, 1);
        assert_eq!(indexed.matches[0].path, "sillon.txt");
        assert_eq!(indexed.matches[0].lines[0].number, 2);
    }
}

#[test]
fn the_scan_sees_what_git_sees_and_never_leaves_the_worktree() {
    let f = fixture(30);
    let search = WorktreeSearch::new(&f.root);
    f.write("notes.md", "écriture fresh_marker_1\n");
    f.write("build/out.c", "fresh_marker_2\n");
    f.write("debug.log", "fresh_marker_3\n");
    std::fs::write(f._dir.path().join("secret.txt"), "fresh_marker_4\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(f._dir.path().join("secret.txt"), f.root.join("link.c")).unwrap();
    let reply = search.grep(&request("fresh_marker_[0-9]", |_| {})).unwrap();
    let paths: Vec<&str> = reply.matches.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(
        paths,
        ["notes.md"],
        "untracked yes; ignored, symlinked and binary no"
    );
    assert_eq!(reply.stats.engine, Engine::Scan);
    assert_eq!(reply.stats.index, IndexState::Off);

    let limited = search
        .grep(&request("struct", |r| r.max_results = 3))
        .unwrap();
    assert_eq!((limited.lines, limited.limit_hit), (3, true));
    let first = &limited.matches[0];
    assert!(
        first.path.starts_with("src/"),
        "sorted by path: {}",
        first.path
    );
    assert!(search.grep(&request("(", |_| {})).is_err());

    // An empty pattern prints a file whole; a missing file is no match, not an error.
    f.write("AGENTS.md", "first\n\nlast\n");
    let whole = search
        .grep(&request("", |r| r.path = Some("AGENTS.md".into())))
        .unwrap();
    let lines: Vec<&str> = whole.matches[0]
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect();
    assert_eq!(lines, ["first", "", "last"]);
    let missing = search
        .grep(&request("", |r| r.path = Some("NOPE.md".into())))
        .unwrap();
    assert_eq!(missing.lines, 0);
}

#[test]
fn the_index_gives_the_scan_reply_through_every_kind_of_change() {
    for watch in [false, true] {
        let f = fixture(120);
        let search = f.ready(watch);
        assert_eq!(search.watching(), watch);
        let mut from_watch = 0;
        from_watch += agree(&search, "clean");

        f.write("src/f001.c", "fresh_marker_1 struct Deadlock\n");
        from_watch += agree(&search, "modified");
        f.write("src/new/added.c", "fresh_marker_2 kmalloc écriture\n");
        from_watch += agree(&search, "untracked");
        f.write("build/gen.c", "fresh_marker_3\n");
        f.write("trace.log", "fresh_marker_4\n");
        from_watch += agree(&search, "ignored");
        std::fs::remove_file(f.root.join("src/f002.c")).unwrap();
        from_watch += agree(&search, "deleted");
        std::fs::rename(f.root.join("src/f004.c"), f.root.join("src/renamed.c")).unwrap();
        from_watch += agree(&search, "renamed");
        f.write(".gitignore", "build/\n");
        from_watch += agree(&search, "ignore rules changed: *.log is no longer ignored");
        f.write("src/f004.c", "back fresh_marker_5\n");
        git(&f.root, &["add", "-A"]);
        git(&f.root, &["commit", "-q", "-m", "agent commit"]);
        from_watch += agree(&search, "agent committed: HEAD moved, the base did not");

        // A late FSEvents barrier falls back to git (still exact); most
        // searches must not need it.
        let total = 8 * requests().len();
        if watch {
            assert!(
                from_watch * 2 > total,
                "{from_watch} of {total} from FSEvents"
            );
        } else {
            assert_eq!(from_watch, 0);
        }
    }
}

#[test]
fn changes_from_before_during_and_after_the_baseline_are_all_seen() {
    let f = fixture(30);
    // Changed before the task starts: only git can know.
    f.write("src/f001.c", "before_start_marker\n");
    let search = f.ready(true);
    // Written while the baseline may still be running: events, git, or both.
    f.write("src/during.c", "during_prime_marker\n");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !search.primed() {
        assert!(std::time::Instant::now() < deadline, "baseline never set");
        std::thread::sleep(Duration::from_millis(5));
    }
    f.write("src/after.c", "after_prime_marker\n");
    for marker in [
        "before_start_marker",
        "during_prime_marker",
        "after_prime_marker",
    ] {
        let reply = search.grep(&request(marker, |_| {})).unwrap();
        assert_eq!(reply.lines, 1, "{marker} not seen");
        assert_eq!(reply.stats.engine, orcharness_kernel_search::Engine::Index);
    }
    assert_eq!(
        agree(&search, "after the baseline"),
        agree(&search, "again")
    );
}

#[test]
fn a_write_is_found_by_the_very_next_search() {
    let f = fixture(60);
    let search = f.ready(true);
    let mut from_watch = 0;
    for i in 0..40 {
        let marker = format!("fresh_marker_{}", 1000 + i);
        f.write(&format!("src/live{}.c", i % 5), &format!("{marker}\n"));
        let reply = search.grep(&request(&marker, |_| {})).unwrap();
        assert_eq!(reply.lines, 1, "write {i} not seen");
        if let IndexState::Ready {
            changes_from: "watch",
            ..
        } = reply.stats.index
        {
            from_watch += 1;
        }
    }
    assert!(
        from_watch >= 35,
        "the barrier fell back to git {} times out of 40",
        40 - from_watch
    );
}

#[test]
fn a_damaged_index_is_rebuilt_or_set_aside_never_trusted() {
    let f = fixture(40);
    drop(f.ready(false));
    let dir = std::fs::read_dir(&f.store)
        .unwrap()
        .flatten()
        .find(|e| e.file_name() != "cookies")
        .unwrap()
        .path()
        .join(&f.base);

    // Damage found on open: rebuilt under the lock.
    let lookup = dir.join("lookup.bin");
    let len = std::fs::metadata(&lookup).unwrap().len();
    std::fs::write(&lookup, vec![0; (len - 3) as usize]).unwrap();
    let search = f.ready(false);
    agree(&search, "rebuilt");
    drop(search);

    // Damage only found when decoding: that search and the next ones scan.
    let postings = dir.join("postings.bin");
    let len = std::fs::metadata(&postings).unwrap().len() as usize;
    std::fs::write(&postings, vec![0x7f; len]).unwrap();
    let search = f.ready(false);
    let reply = search.grep(&request("nvme_submit", |_| {})).unwrap();
    assert_eq!(reply.stats.engine, Engine::Scan);
    assert!(
        matches!(reply.stats.index, IndexState::Failed { .. }),
        "{:?}",
        reply.stats.index
    );
    let scanned = search.grep_scan(&request("nvme_submit", |_| {})).unwrap();
    assert_eq!(reply.matches, scanned.matches);
    assert!(matches!(
        search.grep(&request("x", |_| {})).unwrap().stats.index,
        IndexState::Failed { .. }
    ));
}

#[test]
fn a_repository_over_the_size_limit_is_scanned() {
    let f = fixture(10);
    let search = f.search(false, 100);
    assert!(matches!(
        search.wait_for_index(Duration::from_secs(30)),
        Some(Status::NotReady(IndexState::TooLarge { bytes: 100 }))
    ));
    let reply = search.grep(&request("struct", |_| {})).unwrap();
    assert_eq!(reply.stats.engine, Engine::Scan);
}

#[test]
fn tasks_of_one_repository_share_one_index() {
    let f = fixture(80);
    let (a, b) = (f.search(false, u64::MAX), f.search(false, u64::MAX));
    for search in [&a, &b] {
        assert!(matches!(
            search.wait_for_index(Duration::from_secs(60)),
            Some(Status::Ready(_))
        ));
    }
    let repos: Vec<_> = std::fs::read_dir(&f.store).unwrap().flatten().collect();
    assert_eq!(repos.len(), 1);
    let published: Vec<String> = std::fs::read_dir(repos[0].path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with(".lock"))
        .collect();
    assert_eq!(
        published,
        std::slice::from_ref(&f.base),
        "one index, no leftover build directory"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(repos[0].path().join(&f.base))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
