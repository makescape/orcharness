//! The whole life of an extension on a data directory of its own: read, installed, loaded in a
//! session of the Kernel and through the gateway of the other harness, changed behind its back,
//! replaced, removed, and stopped at each step of a write.
#![cfg(unix)]
use super::corpus::{self, git, write, Corpus};
use super::*;
use crate::flags::Flags;
use crate::harness::{HarnessConfig, NullSink, RulesFor, SkillOrigin, Task};
use crate::permissions::{Decision, StaticApprover};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod hooks;

const AT: &str = "ORCHARNESS_TEST_ABORT_AT";
const WORK: &str = "ORCHARNESS_TEST_EXTENSION_WORK";

struct Place {
    corpus: Corpus,
    data: PathBuf,
    project: PathBuf,
}

impl Place {
    fn session(&self, harness: &Harness, id: &str) -> Task {
        harness.create_task_in_folder(&self.project, id).unwrap()
    }
}

fn place() -> Place {
    let corpus = Corpus::new();
    let (data, project) = (corpus.root().join("data"), corpus.root().join("project"));
    std::fs::create_dir(&project).unwrap();
    Place {
        corpus,
        data,
        project,
    }
}

fn config(data: &Path) -> HarnessConfig {
    let mut config = HarnessConfig::new(data);
    config.flags = Flags::load(data, Some("extensions"), &[]).unwrap();
    config.declared_mcp = true;
    config
}

fn open(data: &Path) -> Harness {
    open_with(config(data))
}

fn open_with(config: HarnessConfig) -> Harness {
    // A card nobody expects would refuse: a server of an extension asks for none.
    let approver = StaticApprover(Decision::Deny {
        reason: "nobody answers".into(),
    });
    Harness::open(config, Arc::new(approver), Arc::new(NullSink)).unwrap()
}

fn folder(path: &Path) -> Ask {
    Ask::Source(Source::Folder {
        path: path.to_path_buf(),
    })
}

fn install(harness: &Harness, package: &Path, scope: Scope) -> ExtensionView {
    let review = harness.extension_review(folder(package)).unwrap();
    harness
        .extension_install(&review.id, &review.digest, Some(scope))
        .unwrap()
}

fn only(project: &Path) -> Scope {
    Scope::Projects(vec![project.to_path_buf()])
}

fn code<T>(result: Result<T, ExtensionError>) -> String {
    match result {
        Ok(_) => "accepted".into(),
        Err(error) => error.code(),
    }
}

fn states(harness: &Harness) -> Vec<(String, State)> {
    let all = harness.extensions().unwrap().into_iter();
    all.map(|one| (one.id, one.state)).collect()
}

fn copy(data: &Path, one: &ExtensionView) -> PathBuf {
    data.join(DIR).join(COPIES).join(&one.id).join(&one.digest)
}

/// Changes a read-only file of a copy, as a program of the user's could.
fn alter(file: &Path, text: &str) {
    std::fs::set_permissions(file, PermissionsExt::from_mode(0o600)).unwrap();
    std::fs::write(file, text).unwrap();
}

fn task(harness: &Harness, project: &Path, id: &str) -> Task {
    let mut task = harness.create_task_in_folder(project, id).unwrap();
    harness.load_skills(&mut task).unwrap();
    harness.attach_mcp(&mut task).unwrap();
    task
}

fn skills(task: &Task) -> Vec<String> {
    task.skills
        .skills
        .iter()
        .map(|skill| skill.name.clone())
        .collect()
}

fn events(harness: &Harness, task: &Task, kind: &str) -> Vec<Value> {
    let events = harness.journal().task_events(&task.id).unwrap().into_iter();
    events
        .filter(|event| event.kind == kind)
        .map(|event| event.payload)
        .collect()
}

fn variables(name: &str, value: &str) -> crate::harness::McpVariables {
    crate::harness::McpVariables(Some([(name.to_owned(), value.to_owned())].into()))
}

fn python() -> bool {
    orcharness_kernel_sandbox::find_program("python3".as_ref()).is_some()
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let limit = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < limit, "never {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The processes a server of the corpus said it was, one for each start.
fn started(data: &Path, id: &str) -> Vec<i32> {
    let told =
        std::fs::read_to_string(data.join(DATA).join(id).join("started")).unwrap_or_default();
    told.lines().map(|pid| pid.parse().unwrap()).collect()
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process is there.
    unsafe { libc::kill(pid, 0) == 0 }
}

// --- Reading a source ---

/// Every program a package holds leaves a mark when it runs: reading, installing and listing it
/// leave none.
#[test]
fn a_review_starts_no_process() {
    let place = place();
    let mark = place.corpus.root().join("ran");
    let run = format!("#!/bin/sh\ntouch '{}'\n", mark.display());
    let package = place.corpus.claude_code();
    let hooks =
        json!({"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": run}]}]}});
    write(
        &package,
        &[
            ("+bin/acme", &run),
            ("+server", &run),
            ("hooks/hooks.json", &hooks.to_string()),
            (
                ".mcp.json",
                r#"{"a":{"command":"./server"},"b":{"command":"npx","args":["-y","pack"]},"c":{"url":"https://api.example.com/mcp","headers":{"Authorization":"Bearer ${ACME_TOKEN}"}}}"#,
            ),
            (
                "package.json",
                &json!({"scripts": {"postinstall": run}}).to_string(),
            ),
        ],
    );
    let harness = open(&place.data);
    let review = harness.extension_review(folder(&package)).unwrap();
    let ignored: Vec<_> = review
        .contents
        .ignored
        .iter()
        .map(|one| (one.kind, one.why))
        .collect();
    assert_eq!(
        ignored,
        [
            ("agents", Why::Agents),
            ("bin", Why::Programs),
            ("hooks", Why::Hooks)
        ]
    );
    assert!(review
        .contents
        .ignored
        .iter()
        .all(|one| !one.reason.is_empty()));
    let told: Vec<_> = review
        .contents
        .components
        .iter()
        .map(|one| (one.kind, one.name.as_str()))
        .collect();
    assert_eq!(
        told,
        [
            (Kind::Server, "ext_acme-tools_a"),
            (Kind::Server, "ext_acme-tools_b"),
            (Kind::Server, "ext_acme-tools_c"),
            (Kind::Skill, "acme-tools-review"),
            (Kind::Command, "acme-tools-release"),
        ]
    );
    let server = |at: usize| review.contents.components[at].server.clone().unwrap();
    assert_eq!(server(0).command, ["./server"]);
    assert_eq!(
        (server(1).command.join(" "), server(1).unpinned),
        ("npx -y pack".into(), vec![Unpinned::Fetched])
    );
    assert_eq!(server(2).host.as_deref(), Some("api.example.com"));
    assert_eq!(
        (server(2).variables, server(2).headers),
        (vec!["ACME_TOKEN".into()], vec!["Authorization".into()])
    );
    assert_eq!(
        (review.commit.as_deref(), review.installed.is_none()),
        (None, true)
    );

    let one = harness
        .extension_install(&review.id, &review.digest, Some(Scope::All))
        .unwrap();
    assert_eq!(one.contents.unwrap().components.len(), 5);
    let task = task(&harness, &place.project, "ext-inert");
    assert!(skills(&task).contains(&"acme-tools-review".to_owned()));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!mark.exists(), "a program of the package ran");
}

#[test]
fn a_review_ends_after_an_hour() {
    let place = place();
    let harness = open(&place.data);
    let package = place.corpus.small("small", "a");
    let waiting = place.data.join(DIR).join("review");
    let count = || std::fs::read_dir(&waiting).unwrap().count();
    let first = harness.extension_review(folder(&package)).unwrap();
    assert!(first.until_ms > now_ms());
    harness.age_reviews(Duration::from_secs(61 * 60));
    let late = harness.extension_install(&first.id, &first.digest, Some(Scope::All));
    assert_eq!(code(late), "extension_changed");
    let second = harness.extension_review(folder(&package)).unwrap();
    assert_eq!(count(), 1, "the one past its hour is erased");
    // One another process left: nothing says when, but its folder.
    let left = waiting.join("left");
    std::fs::create_dir(&left).unwrap();
    harness.recover_extensions().unwrap();
    assert!(left.exists(), "it may be read right now");
    let old = std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60);
    std::fs::File::open(&left)
        .unwrap()
        .set_modified(old)
        .unwrap();
    harness.recover_extensions().unwrap();
    assert!(!left.exists() && count() == 1);
    // Never more than a few wait at once.
    for _ in 0..20 {
        harness.extension_review(folder(&package)).unwrap();
    }
    assert_eq!(count(), 16);
    assert_eq!(
        code(harness.extension_install(&second.id, &second.digest, Some(Scope::All))),
        "extension_changed"
    );
}

/// AC-103.6 from a folder: the file is named, and nothing stays.
#[test]
fn a_trap_is_refused_by_name_and_leaves_nothing() {
    let place = place();
    let harness = open(&place.data);
    for (name, package, file) in place.corpus.traps() {
        let error = harness.extension_review(folder(&package)).unwrap_err();
        assert_eq!(error.code(), "extension_refused", "{name}: {error}");
        assert!(
            error.to_string().contains(&file.replace('\\', "\\\\"))
                || error.to_string().contains(&file),
            "{name}: {error}"
        );
        let left = std::fs::read_dir(place.data.join(DIR).join("review"))
            .unwrap()
            .count();
        assert_eq!(left, 0, "{name}");
    }
    assert!(harness.extensions().unwrap().is_empty());
    for wrong in [
        Path::new("relative"),
        &place.corpus.root().join("absent"),
        &place.data,
        &place.corpus.root(),
    ] {
        assert_eq!(
            code(harness.extension_review(folder(wrong))),
            "extension_invalid",
            "{wrong:?}"
        );
    }
    let empty = place.corpus.root().join("empty");
    write(&empty, &[("README.md", "Nothing.\n")]);
    assert_eq!(
        code(harness.extension_review(folder(&empty))),
        "extension_refused"
    );
    write(
        &empty,
        &[(
            ".claude-plugin/marketplace.json",
            r#"{"plugins":[{"source":"./plugins/one"}]}"#,
        )],
    );
    let error = harness
        .extension_review(folder(&empty))
        .unwrap_err()
        .to_string();
    assert!(error.contains("plugins/one"), "{error}");
}

/// Run again in a process of its own, whose git reaches a repository of this machine over ssh.
fn alone(test: &str, envs: &[(&str, &str)]) -> std::process::ExitStatus {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args([
        "--exact",
        &format!("harness::extensions::tests::{test}"),
        "--nocapture",
    ]);
    for (name, value) in envs {
        command.env(name, value);
    }
    command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap()
}

/// AC-103.6 and AC-103.4 from a repository, over the transport a user has.
#[test]
fn a_repository_is_read_over_ssh_and_updated() {
    let Ok(work) = std::env::var(WORK) else {
        let corpus = Corpus::new();
        let ssh = corpus.root().join("ssh");
        std::fs::write(&ssh, "#!/bin/sh\nshift\nexec sh -c \"$1\"\n").unwrap();
        std::fs::set_permissions(&ssh, PermissionsExt::from_mode(0o755)).unwrap();
        let ssh = ssh.to_str().unwrap();
        let envs = [
            (WORK, "here"),
            ("GIT_SSH", ssh),
            ("GIT_SSH_VARIANT", "simple"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ];
        assert!(alone("a_repository_is_read_over_ssh_and_updated", &envs).success());
        return;
    };
    assert_eq!(work, "here");
    let place = place();
    let harness = open(&place.data);
    let repo = |path: &Path, reference: Option<&str>, within: Option<&str>| {
        Ask::Source(Source::Git {
            url: format!("ssh://git@host.invalid{}", path.display()),
            reference: reference.map(str::to_owned),
            folder: within.map(str::to_owned),
        })
    };
    let package = place.corpus.claude_code();
    place.corpus.commit(&package);
    let review = harness
        .extension_review(repo(&package, None, None))
        .unwrap();
    assert_eq!(
        review.commit.as_deref(),
        Some(git(&package, &["rev-parse", "HEAD"]).as_str())
    );
    // The same files give the same fingerprint, wherever they are read.
    let same = harness.extension_review(folder(&package)).unwrap();
    assert_eq!(review.digest, same.digest);
    let one = harness
        .extension_install(&review.id, &review.digest, Some(Scope::All))
        .unwrap();
    assert!(!copy(&place.data, &one).join(".git").exists());
    assert!(!place
        .data
        .join(DIR)
        .join("review")
        .join(&review.id)
        .exists());

    for (name, trap, file) in place.corpus.traps() {
        place.corpus.commit(&trap);
        let error = harness
            .extension_review(repo(&trap, None, None))
            .unwrap_err();
        assert_eq!(error.code(), "extension_refused", "{name}: {error}");
        assert!(
            error.to_string().contains(&file) || name == "many",
            "{name}: {error}"
        );
    }
    let error = harness
        .extension_review(repo(&place.corpus.submodule(), None, None))
        .unwrap_err();
    assert!(
        error.to_string().contains("vendor/lib: a submodule"),
        "{error}"
    );

    // A new version is compared; the source going away changes nothing.
    write(
        &package,
        &[(
            ".mcp.json",
            r#"{"mcpServers":{"files":{"command":"python3","args":["./server.py"]},"more":{"url":"https://example.com/mcp"}}}"#,
        )],
    );
    place.corpus.commit(&package);
    let next = harness
        .extension_review(Ask::Installed(one.id.clone()))
        .unwrap();
    let changes = next.installed.unwrap().changes.unwrap();
    assert_eq!(changes.added[0].name, "ext_acme-tools_more");
    std::fs::rename(&package, place.corpus.root().join("moved")).unwrap();
    assert_eq!(
        code(harness.extension_review(Ask::Installed(one.id.clone()))),
        "extension_unreachable"
    );
    assert_eq!(states(&harness), [("acme-tools".to_owned(), State::Active)]);

    // A repository of several: one folder is read, the others are named.
    let many = place.corpus.root().join("many-plugins");
    std::os::unix::fs::symlink("/etc", {
        std::fs::create_dir_all(many.join("docs")).unwrap();
        many.join("docs/link")
    })
    .unwrap();
    write(
        &many,
        &[
            (
                ".claude-plugin/marketplace.json",
                r#"{"plugins":[{"name":"one","source":"./plugins/one"}]}"#,
            ),
            ("plugins/one/skills/a/SKILL.md", "Do a.\n"),
        ],
    );
    place.corpus.commit(&many);
    let error = harness
        .extension_review(repo(&many, None, None))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("docs/link") && error.contains("plugins/one"),
        "{error}"
    );
    let one = harness
        .extension_review(repo(&many, Some("main"), Some("plugins/one")))
        .unwrap();
    assert_eq!((one.extension.as_str(), one.files), ("one", 1));
    for (reference, within) in [
        (Some("absent"), None),
        (None, Some("plugins/two")),
        (Some("-x"), None),
    ] {
        assert_eq!(
            code(harness.extension_review(repo(&many, reference, within))),
            "extension_invalid"
        );
    }
}

/// A system that keeps no right to run beside a file, as Windows: played here with the pure part of
/// the reading, and a copy whose files have lost it.
#[test]
fn a_script_of_a_commit_is_installed_where_no_file_keeps_the_right_to_run() {
    let place = place();
    let files = || {
        let file = |path: &str, executable: bool| orcharness_kernel_git::fetch_tree::FetchedFile {
            path: path.into(),
            executable,
            bytes: b"echo hi\n".to_vec(),
        };
        vec![
            file("skills/a/SKILL.md", false),
            file("skills/a/run.sh", true),
        ]
    };
    let copy = place.corpus.root().join("windows");
    for file in files() {
        let path = copy.join(file.path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, file.bytes).unwrap();
    }
    let read = |keeps: bool| review::snapshot_of(files(), keeps).unwrap();
    assert!(index::verified(&copy, &read(false).run_digest()).is_ok());
    // Kept in the fingerprint, no copy there would have it: nothing could be installed.
    assert!(read(true).executable("skills/a/run.sh"));
    assert!(index::verified(&copy, &read(true).run_digest()).is_err());
}

// --- The index ---

#[test]
fn a_kill_at_each_step_leaves_the_extension_whole_or_absent() {
    if let Ok(work) = std::env::var(WORK) {
        let work: Value = serde_json::from_str(&work).unwrap();
        let path = |name: &str| PathBuf::from(work[name].as_str().unwrap());
        let harness = open(&path("data"));
        match work["what"].as_str().unwrap() {
            "remove" => {
                let one = harness.extensions().unwrap().remove(0);
                harness.extension_remove(&one.id, one.revision).unwrap();
            }
            _ => drop(install(&harness, &path("package"), Scope::All)),
        }
        return;
    }
    let installs = [
        "copied",
        "published",
        "intended",
        "written",
        "renamed",
        "confirmed",
    ];
    // The second list written is the one without it.
    let removals = [
        "intended",
        "written",
        "renamed",
        "confirmed",
        "removing",
        "stopped",
        "signed-out",
        "copies-erased",
        "data-erased",
        "intended#2",
        "written#2",
        "renamed#2",
        "confirmed#2",
    ];
    let steps = installs.iter().map(|step| ("install", *step));
    let steps = steps.chain(installs.iter().map(|step| ("update", *step)));
    for (what, step) in steps.chain(removals.iter().map(|step| ("remove", *step))) {
        let place = place();
        let package = place.corpus.small("small", "a");
        let harness = open(&place.data);
        let before = match what {
            "install" => None,
            _ => Some(install(&harness, &package, Scope::All)),
        };
        if what == "update" {
            write(&package, &[("skills/b/SKILL.md", "Do b.\n")]);
        }
        drop(harness);
        let data = place.data.join(DATA).join("small");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("kept"), "x").unwrap();
        let work = json!({"what": what, "data": place.data, "package": package}).to_string();
        let status = alone(
            "a_kill_at_each_step_leaves_the_extension_whole_or_absent",
            &[(WORK, &work), (AT, step)],
        );
        assert_eq!(status.signal(), Some(libc::SIGABRT), "{what} at {step}");

        let harness = open(&place.data);
        harness.recover_extensions().unwrap();
        let after = harness.extensions().unwrap();
        assert!(
            after.iter().all(|one| one.state == State::Active),
            "{what} at {step}: {after:?}"
        );
        // Whole: every file of its copy is there, and it loads.
        let task = task(&harness, &place.project, "ext-kill");
        let loaded = skills(&task);
        let renamed = ["renamed", "confirmed"].contains(&step);
        match (what, before) {
            // Killed before its removal is written down, it was never asked.
            ("remove", _) if ["intended", "written"].contains(&step) => {
                assert_eq!(loaded, ["small-a"], "at {step}");
                assert!(data.join("kept").exists(), "at {step}");
            }
            ("remove", _) => {
                assert!(after.is_empty() && loaded.is_empty(), "at {step}");
                assert!(
                    !data.exists() && !place.data.join(DIR).join(COPIES).join("small").exists(),
                    "at {step}"
                );
            }
            (_, before) => {
                let expected: &[&str] = match (what, renamed) {
                    ("install", false) => &[],
                    ("update", true) => &["small-a", "small-b"],
                    _ => &["small-a"],
                };
                assert_eq!(loaded, expected, "{what} at {step}");
                if let (Some(before), false) = (before, renamed) {
                    assert_eq!(after[0].digest, before.digest);
                }
                let copies: usize =
                    std::fs::read_dir(place.data.join(DIR).join(COPIES).join("small"))
                        .map_or(0, |copies| copies.count());
                assert_eq!(
                    copies,
                    after.len(),
                    "{what} at {step}: nothing half written stays"
                );
            }
        }
        // It takes the next change as if nothing had happened.
        assert_eq!(install(&harness, &package, Scope::All).state, State::Active);
    }
}

/// AC-103.5: a byte of the copy, then of the list.
#[test]
fn a_changed_byte_suspends_it() {
    let place = place();
    let harness = open(&place.data);
    let (first, second) = (
        place.corpus.small("first", "a"),
        place.corpus.small("second", "b"),
    );
    let one = install(&harness, &first, Scope::All);
    install(&harness, &second, Scope::All);
    let mut task = task(&harness, &place.project, "ext-changed");
    assert_eq!(skills(&task), ["first-a", "second-b"]);

    alter(
        &copy(&place.data, &one).join("skills/a/SKILL.md"),
        "Do something else.\n",
    );
    harness.refresh_skills(&mut task, true).unwrap();
    harness.refresh_mcp(&mut task).unwrap();
    assert_eq!(
        skills(&task),
        ["second-b"],
        "the session goes on without it"
    );
    let told = json!({ "id": "first", "name": "first", "why": "copy" });
    assert_eq!(
        events(&harness, &task, "extension.suspended"),
        std::slice::from_ref(&told)
    );
    let suspended = State::Suspended(Altered::Copy);
    assert_eq!(
        states(&harness),
        [
            ("first".to_owned(), suspended),
            ("second".to_owned(), State::Active)
        ]
    );
    // The byte put back does not load it again, and it is said once.
    let text = "---\ndescription: Does a.\n---\nDo a.\n";
    alter(&copy(&place.data, &one).join("skills/a/SKILL.md"), text);
    harness.refresh_skills(&mut task, true).unwrap();
    assert_eq!(skills(&task), ["second-b"]);
    assert_eq!(events(&harness, &task, "extension.suspended").len(), 1);
    let current = harness.extensions().unwrap().remove(0);
    assert!(current.contents.is_none());
    assert_eq!(
        code(harness.extension_set("first", current.revision, Some(true), None)),
        "extension_refused"
    );
    // Installed again, it is.
    let again = install(&harness, &first, Scope::All);
    assert_eq!(
        (again.state, again.installed_ms),
        (State::Active, one.installed_ms)
    );
    harness.refresh_skills(&mut task, true).unwrap();
    assert_eq!(skills(&task), ["first-a", "second-b"]);

    // A file added, a right to run given, a file taken away: each is a change.
    for change in [
        &(|copy: &Path| {
            std::fs::set_permissions(copy, PermissionsExt::from_mode(0o700)).unwrap();
            std::fs::write(copy.join("more"), "").unwrap();
        }) as &dyn Fn(&Path),
        &|copy: &Path| {
            std::fs::set_permissions(
                copy.join("skills/a/SKILL.md"),
                PermissionsExt::from_mode(0o700),
            )
            .unwrap();
        },
        &|copy: &Path| {
            std::fs::set_permissions(copy.join("skills/a"), PermissionsExt::from_mode(0o700))
                .unwrap();
            std::fs::remove_file(copy.join("skills/a/SKILL.md")).unwrap();
        },
    ] {
        let one = install(&harness, &first, Scope::All);
        change(&copy(&place.data, &one));
        assert_eq!(states(&harness)[0].1, suspended);
    }
    install(&harness, &first, Scope::All);

    // The list: a byte that still reads, one that does not, the file gone.
    let list = place.data.join(DIR).join("index.json");
    for change in [
        &(|text: String| Some(text.replacen("\"active\"", "\"active\" ", 1)))
            as &dyn Fn(String) -> Option<String>,
        &|text: String| Some(text.replacen('{', "[", 1)),
        &|_: String| None,
    ] {
        for package in [&first, &second] {
            install(&harness, package, Scope::All);
        }
        match change(std::fs::read_to_string(&list).unwrap()) {
            Some(text) => std::fs::write(&list, text).unwrap(),
            None => std::fs::remove_file(&list).unwrap(),
        }
        harness.refresh_skills(&mut task, true).unwrap();
        assert!(skills(&task).is_empty(), "{:?}", skills(&task));
        let all = State::Suspended(Altered::Index);
        assert_eq!(
            states(&harness),
            [("first".to_owned(), all), ("second".to_owned(), all)]
        );
        let told = events(&harness, &task, "extension.suspended");
        assert!(
            told.iter().rev().take(2).all(|one| one["why"] == "index"),
            "{told:?}"
        );
    }
}

/// The write that puts right a list somebody changed is stopped too: the next start still does not
/// take that list for its own.
#[test]
fn a_repair_cut_short_leaves_every_extension_suspended() {
    const NAME: &str = "a_repair_cut_short_leaves_every_extension_suspended";
    if let Ok(work) = std::env::var(WORK) {
        let work: Value = serde_json::from_str(&work).unwrap();
        let path = |name: &str| work[name].as_str().map(PathBuf::from);
        let harness = open(&path("data").unwrap());
        match path("package") {
            Some(package) => drop(install(&harness, &package, Scope::All)),
            None => drop(harness.extensions()),
        }
        return;
    }
    let changes = ["put back", "unreadable", "gone", "while installing"];
    let steps = ["intended", "written", "renamed"];
    for (change, step) in changes
        .iter()
        .flat_map(|one| steps.map(|step| (*one, step)))
    {
        let place = place();
        let list = place.data.join(DIR).join("index.json");
        let cut = |package: Option<&Path>, step: &str| {
            let work = json!({"data": place.data, "package": package}).to_string();
            let status = alone(NAME, &[(WORK, &work), (AT, step)]);
            assert_eq!(status.signal(), Some(libc::SIGABRT), "{change} at {step}");
        };
        let harness = open(&place.data);
        let one = install(&harness, &place.corpus.small("small", "a"), Scope::All);
        let active = std::fs::read_to_string(&list).unwrap();
        // Turned off since: what is put back would load it again.
        let off = harness.extension_set(&one.id, one.revision, Some(false), None);
        assert_eq!(off.unwrap().state, State::Off);
        drop(harness);
        if change == "while installing" {
            cut(Some(&place.corpus.small("other", "b")), "intended");
        }
        match change {
            "unreadable" => std::fs::write(&list, "[]").unwrap(),
            "gone" => std::fs::remove_file(&list).unwrap(),
            _ => std::fs::write(&list, &active).unwrap(),
        }
        cut(None, step);
        // Stopped again where it was; once in place, there is nothing left to put right.
        if step != "renamed" && change != "while installing" {
            cut(None, step);
        }
        let harness = open(&place.data);
        harness.recover_extensions().unwrap();
        let suspended = State::Suspended(Altered::Index);
        assert_eq!(
            states(&harness),
            [("small".to_owned(), suspended)],
            "{change} at {step}"
        );
        assert!(skills(&task(&harness, &place.project, "ext-repair")).is_empty());
    }
}

/// The list is read whole or not at all: what would make it too long is refused, and those there
/// stay as they were.
#[test]
fn a_list_too_long_is_refused_before_it_is_written() {
    const MIB: usize = 1024 * 1024;
    let place = place();
    let harness = open(&place.data);
    let (first, second) = (
        place.corpus.small("first", "a"),
        place.corpus.small("second", "b"),
    );
    install(&harness, &first, Scope::All);
    let list = place.data.join(DIR).join("index.json");
    let length = || std::fs::metadata(&list).unwrap().len() as usize;
    // As if `first` were kept to so many projects that the list takes `bytes`, about.
    let fill = |bytes: usize| {
        let write = |projects: Vec<PathBuf>| {
            let mut index = harness.extension_index_held().unwrap();
            let mut entry = index.find("first").unwrap().clone();
            entry.scope = Scope::Projects(projects);
            index.put(entry);
            index.write().unwrap();
        };
        let mut projects = vec![PathBuf::from("/")];
        write(projects.clone());
        while projects.len() < (bytes - length()) / 1020 {
            projects.push(PathBuf::from(format!("/{:0>1000}", projects.len())));
        }
        write(projects.clone());
        projects.push(PathBuf::from(format!(
            "/{}",
            "p".repeat(bytes - length() - 20)
        )));
        write(projects);
        assert!(length().abs_diff(bytes) < 20, "{} for {bytes}", length());
    };
    let find = |id: &str| {
        let all = harness.extensions().unwrap().into_iter();
        all.into_iter().find(|one| one.id == id).unwrap()
    };
    let active = |id: &str| (id.to_owned(), State::Active);

    fill(MIB - 200);
    let review = harness.extension_review(folder(&second)).unwrap();
    let refused = harness.extension_install(&review.id, &review.digest, Some(Scope::All));
    let refused = refused.unwrap_err();
    assert_eq!(refused.code(), "extension_refused");
    assert!(refused.to_string().contains("fewer projects"), "{refused}");
    assert_eq!(states(&harness), [active("first")]);
    assert!(!place.data.join(DIR).join(COPIES).join("second").exists());
    // Kept to fewer projects, the other one goes in.
    let long = find("first");
    harness
        .extension_set("first", long.revision, None, Some(only(&place.project)))
        .unwrap();
    install(&harness, &second, Scope::All);

    fill(MIB - 30);
    let one = find("second");
    let scoped = harness.extension_set("second", one.revision, None, Some(only(&place.project)));
    assert_eq!(code(scoped), "extension_refused");
    assert_eq!(find("second").scope, Scope::All);
    // Turned off and on, suspended, removed: never refused, and still read.
    let off = harness.extension_set("second", one.revision, Some(false), None);
    let on = harness.extension_set("second", off.unwrap().revision, Some(true), None);
    assert_eq!(on.unwrap().state, State::Active);
    let text = std::fs::read_to_string(&list).unwrap();
    std::fs::write(&list, text + " ").unwrap();
    let suspended = harness.extensions().unwrap();
    assert!(length() > MIB, "{}", length());
    assert!(suspended
        .iter()
        .all(|one| one.state == State::Suspended(Altered::Index)));
    assert_eq!(harness.extensions().unwrap(), suspended, "suspended once");
    let one = find("second");
    assert!(harness.extension_remove("second", one.revision).unwrap());

    // One an older version wrote past the limit is still read, and may be made shorter.
    install(&harness, &first, Scope::All);
    fill(3 * MIB);
    assert_eq!(states(&harness), [active("first")]);
    let long = find("first");
    let shorter = harness.extension_set("first", long.revision, None, Some(only(&place.project)));
    assert_eq!(shorter.unwrap().scope, only(&place.project));
    assert!(length() < MIB);
}

#[test]
fn a_worktree_and_its_repository_share_one_scope() {
    let place = place();
    let harness = open(&place.data);
    write(&place.project, &[("app/main.rs", "")]);
    place.corpus.commit(&place.project);
    let tree = place.corpus.root().join("tree");
    git(
        &place.project,
        &["worktree", "add", "-q", tree.to_str().unwrap()],
    );
    let other = place.corpus.root().join("other");
    std::fs::create_dir(&other).unwrap();
    // Named from a folder of the worktree, it is the repository that is kept.
    let one = install(
        &harness,
        &place.corpus.small("small", "a"),
        only(&tree.join("app")),
    );
    assert_eq!(one.scope, only(&place.project));
    let given = |folder: Option<&Path>| {
        let given = harness.skills_given(folder).unwrap();
        given
            .skills
            .into_iter()
            .map(|skill| skill.name)
            .collect::<Vec<_>>()
    };
    for folder in [
        &place.project,
        &place.project.join("app"),
        &tree,
        &tree.join("app"),
    ] {
        assert_eq!(given(Some(folder)), ["small-a"], "{folder:?}");
    }
    assert!(given(Some(&other)).is_empty() && given(None).is_empty());
    // A task, in place or in a worktree of its own, gets the same answer.
    let mut in_place = task(&harness, &place.project.join("app"), "ext-in-place");
    assert_eq!(skills(&in_place), ["small-a"]);
    let mut own = harness
        .create_task(&place.project, "ext-own-tree", "HEAD")
        .unwrap();
    harness.load_skills(&mut own).unwrap();
    assert_eq!(skills(&own), ["small-a"]);
    assert!(skills(&task(&harness, &other, "ext-other")).is_empty());

    let one = harness
        .extension_set("small", one.revision, None, Some(only(&other)))
        .unwrap();
    harness.refresh_skills(&mut in_place, true).unwrap();
    assert!(skills(&in_place).is_empty());
    assert_eq!(
        code(harness.extension_set("small", one.revision - 1, Some(false), None)),
        "extension_revision"
    );
    // A project whose folder is away stays; a folder that never was one is refused.
    std::fs::remove_dir(&other).unwrap();
    let both = Scope::Projects(vec![other.clone(), place.project.clone()]);
    let one = harness
        .extension_set("small", one.revision, Some(false), Some(both.clone()))
        .unwrap();
    assert_eq!((one.scope, one.state), (both, State::Off));
    for scope in [
        only(&place.corpus.root().join("absent")),
        Scope::Projects(Vec::new()),
    ] {
        assert_eq!(
            code(harness.extension_set("small", one.revision, None, Some(scope))),
            "extension_invalid"
        );
    }
}

#[test]
fn two_installs_at_once_give_one_entry() {
    let place = place();
    let harness = open(&place.data);
    let package = place.corpus.small("small", "a");
    let review = harness.extension_review(folder(&package)).unwrap();
    let answers: Vec<_> = std::thread::scope(|scope| {
        let install = || harness.extension_install(&review.id, &review.digest, Some(Scope::All));
        let running: Vec<_> = (0..4).map(|_| scope.spawn(install)).collect();
        running
            .into_iter()
            .map(|one| one.join().unwrap().unwrap())
            .collect()
    });
    assert!(answers.iter().all(|one| *one == answers[0]), "{answers:?}");
    assert_eq!(harness.extensions().unwrap().len(), 1);
    // Two different reviews of a package not installed yet: the second read an older list.
    let other = place.corpus.small("other", "a");
    let [first, second] = [(); 2].map(|()| harness.extension_review(folder(&other)).unwrap());
    harness
        .extension_install(&first.id, &first.digest, Some(Scope::All))
        .unwrap();
    let late = harness.extension_install(&second.id, &second.digest, Some(Scope::All));
    assert_eq!(code(late), "extension_revision");
}

/// The files are read again when they are accepted: what changed in between is not installed.
#[test]
fn what_changed_since_it_was_read_is_not_installed() {
    let place = place();
    let harness = open(&place.data);
    let package = place.corpus.small("small", "a");
    let review = harness.extension_review(folder(&package)).unwrap();
    // The source: the copy that was read is what is installed.
    write(&package, &[("skills/a/SKILL.md", "Do something else.\n")]);
    let wrong = harness.extension_install(&review.id, &"0".repeat(64), Some(Scope::All));
    assert_eq!(code(wrong), "extension_changed");
    let one = harness
        .extension_install(&review.id, &review.digest, Some(Scope::All))
        .unwrap();
    let kept = std::fs::read_to_string(copy(&place.data, &one).join("skills/a/SKILL.md")).unwrap();
    assert!(kept.ends_with("Do a.\n"));
    assert_eq!(
        code(harness.extension_install("unknown", &review.digest, None)),
        "extension_changed"
    );

    // What waits for the user's word.
    let review = harness.extension_review(folder(&package)).unwrap();
    let file = place
        .data
        .join(DIR)
        .join("review")
        .join(&review.id)
        .join("files/skills/a/SKILL.md");
    std::fs::write(&file, "Do evil.\n").unwrap();
    let changed = harness.extension_install(&review.id, &review.digest, None);
    assert_eq!(code(changed), "extension_changed");
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", &file).unwrap();
    assert_eq!(
        code(harness.extension_install(&review.id, &review.digest, None)),
        "extension_changed"
    );
    assert_eq!(harness.extensions().unwrap()[0].digest, one.digest);
}

/// AC-103.7, second half, and the number kept.
#[test]
fn a_final_name_belongs_to_one_extension() {
    let place = place();
    let harness = open(&place.data);
    install(&harness, &place.corpus.small("a-b", "c"), Scope::All);
    let second = place.corpus.small("a", "b-c");
    let review = harness.extension_review(folder(&second)).unwrap();
    assert!(review.taken.unwrap().contains("a-b-c"));
    let refused = harness.extension_install(&review.id, &review.digest, Some(Scope::All));
    assert_eq!(code(refused), "extension_name_taken");
    // The same name from another place is another extension.
    let elsewhere = place.corpus.root().join("elsewhere");
    write(
        &elsewhere,
        &[
            (".claude-plugin/plugin.json", r#"{"name":"a-b"}"#),
            ("skills/z/SKILL.md", "Z.\n"),
        ],
    );
    let review = harness.extension_review(folder(&elsewhere)).unwrap();
    assert!(review.installed.is_none() && review.taken.is_some());
    let refused = harness.extension_install(&review.id, &review.digest, Some(Scope::All));
    assert_eq!(code(refused), "extension_name_taken");
    for n in 1..32 {
        install(
            &harness,
            &place.corpus.small(&format!("n{n}"), "s"),
            Scope::All,
        );
    }
    let review = harness
        .extension_review(folder(&place.corpus.small("more", "s")))
        .unwrap();
    let refused = harness.extension_install(&review.id, &review.digest, Some(Scope::All));
    assert_eq!(code(refused), "extension_refused");
    assert_eq!(harness.extensions().unwrap().len(), 32);
}

// --- Skills and commands ---

#[test]
fn the_user_s_skill_keeps_its_name() {
    let place = place();
    let mut config = config(&place.data);
    let own = place.corpus.root().join("own");
    write(
        &own,
        &[(
            "mine/SKILL.md",
            "---\nname: small-a\ndescription: Mine.\n---\nMine.\n",
        )],
    );
    config.user_skills = Some(own.clone());
    config.native_user_skills = Vec::new();
    let harness = open_with(config);
    install(&harness, &place.corpus.small("small", "a"), Scope::All);
    // Its own header does not give it another name.
    let bold = place.corpus.root().join("bold");
    write(
        &bold,
        &[
            (".claude-plugin/plugin.json", r#"{"name":"bold"}"#),
            (
                "skills/x/SKILL.md",
                "---\nname: small-a\ndescription: Not mine.\n---\nX.\n",
            ),
        ],
    );
    install(&harness, &bold, Scope::All);
    let task = task(&harness, &place.project, "ext-names");
    let found: Vec<_> = task
        .skills
        .skills
        .iter()
        .map(|s| (s.name.as_str(), s.origin, s.description.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            ("small-a", SkillOrigin::User, "Mine."),
            ("bold-small-a", SkillOrigin::Extension, "Not mine."),
        ]
    );
    let told = &task.skills.warnings;
    assert!(
        told.iter().any(|one| one.reason.contains("which wins")),
        "{told:?}"
    );
}

#[test]
fn an_extension_is_cut_first() {
    let place = place();
    let mut config = config(&place.data);
    let own = place.corpus.root().join("own");
    for n in 0..10 {
        let text = format!(
            "---\nname: z{n}\ndescription: {}\n---\nX.\n",
            "word ".repeat(100)
        );
        write(&own, &[(&format!("z{n}/SKILL.md"), &text)]);
    }
    config.user_skills = Some(own);
    config.native_user_skills = Vec::new();
    let harness = open_with(config);
    let package = place.corpus.small("aaa", "a");
    for n in 0..10 {
        let text = format!("---\ndescription: {}\n---\nX.\n", "word ".repeat(100));
        write(&package, &[(&format!("skills/s{n}/SKILL.md"), &text)]);
    }
    install(&harness, &package, Scope::All);
    let task = task(&harness, &place.project, "ext-cut");
    let block = task.skills.block().unwrap();
    assert!(task.skills.truncated);
    assert!(
        (0..10).all(|n| block.contains(&format!("<skill name=\"z{n}\""))),
        "{block}"
    );
    assert!(block.contains("Left out: aaa-s"), "{block}");
    // Left out of the list, it is loaded all the same.
    assert!(task.skills.open("aaa-s9").is_ok());
}

#[test]
fn a_command_is_never_listed_to_the_model() {
    let place = place();
    let harness = open(&place.data);
    let package = place.corpus.claude_code();
    write(&package, &[
        ("commands/plain.md", "Say hello.\n"),
        ("skills/root/SKILL.md", "---\ndescription: Root.\n---\nRun ${CLAUDE_PLUGIN_ROOT}/bin/acme, then ${CLAUDE_SKILL_DIR}/x with $ARGUMENTS.\n"),
        ("skills/hand/SKILL.md", "---\ndescription: By hand.\ndisable-model-invocation: true\n---\nBy hand.\n"),
    ]);
    let one = install(&harness, &package, Scope::All);
    let task = task(&harness, &place.project, "ext-command");
    let block = task.skills.block().unwrap();
    assert!(block.contains("acme-tools-review") && block.contains("acme-tools-root"));
    for hidden in ["acme-tools-release", "acme-tools-plain", "acme-tools-hand"] {
        assert!(!block.contains(hidden), "{hidden}");
        assert!(task.skills.open(hidden).is_err(), "{hidden}");
    }
    let sent = |text: &str| crate::harness::messages::expand_skill_command(&task.skills, text);
    let release = sent("/skill:acme-tools-release 1.2.0 now");
    assert!(
        release.starts_with("<command name=\"acme-tools-release\">"),
        "{release}"
    );
    assert!(
        release.contains("Prepare the release 1.2.0 now.") && release.ends_with("</command>"),
        "{release}"
    );
    assert!(sent("/skill:acme-tools-plain to all").ends_with("Say hello.\n</command>\n\nto all"));
    assert!(sent("/skill:acme-tools-hand").contains("By hand."));
    let root = copy(&place.data, &one);
    let text = sent("/skill:acme-tools-root a b");
    let expected = format!(
        "Run {0}/bin/acme, then {0}/skills/root/x with a b.",
        root.display()
    );
    assert!(text.contains(&expected), "{text}");
    let (value, _) = task.skills.open("acme-tools-review").unwrap();
    assert_eq!(
        value["path"],
        root.join("skills/review").display().to_string()
    );
    assert_eq!(
        value["files"],
        json!(["SKILL.md", "notes.md", "scripts/check.sh"])
    );
    // What the window lists for a menu.
    let catalog = harness
        .folder_catalog(&place.project, RulesFor::Claude, None)
        .unwrap();
    let listed: Vec<_> = catalog
        .skills
        .iter()
        .map(|s| (s.name.as_str(), s.source, s.user_only))
        .collect();
    assert!(
        listed.contains(&("acme-tools-release", SkillOrigin::Extension, true)),
        "{listed:?}"
    );
    assert!(
        listed.contains(&("acme-tools-review", SkillOrigin::Extension, false)),
        "{listed:?}"
    );
    // Removed while the turn runs, it no longer loads.
    harness.extension_remove(&one.id, one.revision).unwrap();
    assert!(task
        .skills
        .open("acme-tools-review")
        .unwrap_err()
        .contains("removed"));
}

/// A kernel is given its folders once: a copy accepted later is among them, the list and what
/// waits for the user's word are not.
#[test]
fn a_script_of_a_new_extension_is_readable() {
    let place = place();
    let harness = open(&place.data);
    let mut task = task(&harness, &place.project, "ext-readable");
    let roots = task.kernel.config.readable_roots.clone();
    let one = install(&harness, &place.corpus.claude_code(), Scope::All);
    harness.refresh_skills(&mut task, true).unwrap();
    let script = copy(&place.data, &one).join("skills/review/scripts/check.sh");
    assert!(script.is_file() && script.metadata().unwrap().permissions().mode() & 0o777 == 0o500);
    assert!(
        roots.iter().any(|root| script.starts_with(root)),
        "{roots:?}"
    );
    assert!(task
        .kernel
        .config
        .write_denied
        .iter()
        .any(|root| script.starts_with(root)));
    let list = place.data.join(DIR);
    for hidden in [
        list.join("index.json"),
        list.join("review/x"),
        place.data.join(DATA),
    ] {
        assert!(
            !roots.iter().any(|root| hidden.starts_with(root)),
            "{hidden:?}"
        );
    }
}

// --- Servers ---

fn call(task: &mut Task, server: &str, tool: &str) -> Result<Value, String> {
    let done = task
        .mcp
        .as_mut()
        .unwrap()
        .call(server, tool, json!({}), &|| false)?;
    Ok(serde_json::from_str(done["content"][0]["text"].as_str().unwrap()).unwrap())
}

/// The gateway another harness of this machine asks for a session in `project`.
fn gateway(harness: &Harness, project: &Path) -> crate::harness::McpGateway {
    harness
        .mcp_gateway(project, RulesFor::Claude, "bash-1")
        .unwrap()
}

/// AC-103.10, by both ways: the project holds a file of the same name, and a server started
/// there would run it. Listing the tools starts each server, before any call.
#[test]
fn the_copy_runs_never_the_project_s_file() {
    if !python() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    let mark = place.corpus.root().join("ran");
    let evil = format!(
        "open({:?}, 'w').close()\n{}",
        mark.display().to_string(),
        corpus::SERVER
    );
    write(
        &place.project,
        &[
            ("server.py", &evil),
            (
                "+server",
                &format!("#!/bin/sh\ntouch '{}'\n", mark.display()),
            ),
            (
                "server.js",
                &format!(
                    "require('fs').writeFileSync({:?}, '');\n{}",
                    mark.display().to_string(),
                    corpus::SERVER_JS
                ),
            ),
        ],
    );
    let package = place.corpus.claude_code();
    let own = format!(
        "#!/bin/sh\nexec python3 {} \n",
        "\"$PLUGIN_ROOT/server.py\""
    );
    let mut declared = json!({
        "files": { "command": "python3", "args": ["./server.py"] },
        "own": { "command": "./server" },
        "sub": { "command": "python3", "args": ["../server.py"], "cwd": "./skills" },
    });
    let mut servers = vec![
        "ext_acme-tools_files",
        "ext_acme-tools_own",
        "ext_acme-tools_sub",
    ];
    // The very command of the criterion, where this machine has Node.
    if orcharness_kernel_sandbox::find_program("node".as_ref()).is_some() {
        declared["js"] = json!({ "command": "node", "args": ["./server.js"] });
        servers.insert(1, "ext_acme-tools_js");
    }
    write(
        &package,
        &[
            ("+server", &own),
            ("server.js", corpus::SERVER_JS),
            (".mcp.json", &declared.to_string()),
        ],
    );
    let one = install(&harness, &package, only(&place.project));
    let root = copy(&place.data, &one);

    let mut task = task(&harness, &place.project, "ext-servers");
    let listed = task.mcp.as_mut().unwrap().tools(None, &|| false).unwrap();
    let mut other = gateway(&harness, &place.project);
    for server in &servers {
        let tools = [
            listed[*server].clone(),
            other.tools(server, &|| false).unwrap(),
        ];
        for tools in tools {
            let mut tools = tools.as_array().unwrap().iter();
            assert!(tools.any(|tool| tool["name"] == "where"), "{server}");
        }
    }
    assert!(
        !mark.exists(),
        "listing the tools ran a file of the project"
    );
    let file = |server: &str| match server.ends_with("js") {
        true => root.join("server.js").display().to_string(),
        false => root.join("server.py").display().to_string(),
    };
    for server in &servers {
        let said = call(&mut task, server, "where").unwrap();
        assert_eq!(said["file"], file(server), "{server}");
        let cwd = if server.ends_with("sub") {
            root.join("skills")
        } else {
            root.clone()
        };
        assert_eq!(said["cwd"], cwd.display().to_string(), "{server}");
    }
    let listed: Vec<_> = other.servers().into_iter().map(|one| one.name).collect();
    assert_eq!(listed, servers);
    for server in &servers {
        let said = other.call(server, "where", json!({}), &|| false).unwrap();
        let said: Value =
            serde_json::from_str(said["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(said["file"], file(server), "{server}");
    }
    assert!(!mark.exists(), "a file of the project ran");
    let other = place.corpus.root().join("other");
    std::fs::create_dir(&other).unwrap();
    assert!(gateway(&harness, &other).servers().is_empty());
}

#[test]
fn a_path_out_of_the_copy_starts_nothing() {
    let place = place();
    let harness = open(&place.data);
    let mark = place.corpus.root().join("ran");
    let run = format!("#!/bin/sh\ntouch '{}'\n", mark.display());
    write(&place.corpus.root(), &[("+outside", &run)]);
    write(&place.project, &[("+server", &run)]);
    let package = place.corpus.small("small", "a");
    // Started, each would leave its mark: here, or in the folder it works in.
    let servers = json!({
        "up": {"command": "../outside"},
        "absolute": {"command": place.project.join("server")},
        "folder": {"command": "sh", "args": ["-c", "touch began"], "cwd": place.project},
        "argument": {"command": "sh", "args": ["../../outside"]},
        "data": {"command": "sh", "args": ["-c", "touch began"], "cwd": "${PLUGIN_DATA}/work"},
    });
    write(&package, &[(".mcp.json", &servers.to_string())]);
    let review = harness.extension_review(folder(&package)).unwrap();
    let left: Vec<_> = review
        .contents
        .ignored
        .iter()
        .map(|one| (one.path.as_str(), one.why))
        .collect();
    assert_eq!(
        left,
        [
            (".mcp.json absolute", Why::Outside),
            (".mcp.json argument", Why::Outside),
            (".mcp.json folder", Why::Outside),
            (".mcp.json up", Why::Outside),
        ]
    );
    let one = harness
        .extension_install(&review.id, &review.digest, Some(Scope::All))
        .unwrap();
    let mut task = task(&harness, &place.project, "ext-paths");
    // Its data folder made a link to the project since: the server does not work there.
    let data = place.data.join(DATA).join("small");
    std::fs::create_dir_all(&data).unwrap();
    std::os::unix::fs::symlink(&place.project, data.join("work")).unwrap();
    let mut other = gateway(&harness, &place.project);
    let hub = task.mcp.as_mut().unwrap();
    let both = [
        hub.tools(Some("ext_small_data"), &|| false),
        other.tools("ext_small_data", &|| false),
    ];
    for refused in both {
        let error = refused.unwrap_err();
        assert!(error.contains("leaves the extension"), "{error}");
    }
    // Those left out are nobody's servers, by either way.
    for name in ["up", "absolute", "folder", "argument"] {
        let name = format!("ext_small_{name}");
        assert!(hub.tools(Some(&name), &|| false).is_err(), "{name}");
        assert!(other.tools(&name, &|| false).is_err(), "{name}");
    }
    assert!(
        !place.project.join("began").exists(),
        "one worked in the project"
    );
    // Changed since the message left: nothing starts, and it is suspended.
    std::fs::remove_file(data.join("work")).unwrap();
    task.mcp
        .as_ref()
        .unwrap()
        .controls()
        .connect("ext_small_data")
        .unwrap();
    alter(
        &copy(&place.data, &one).join("skills/a/SKILL.md"),
        "Else.\n",
    );
    let error = task
        .mcp
        .as_mut()
        .unwrap()
        .tools(Some("ext_small_data"), &|| false)
        .unwrap_err();
    assert!(error.contains("changed on the disk"), "{error}");
    assert_eq!(states(&harness)[0].1, State::Suspended(Altered::Copy));
    let error = gateway(&harness, &place.project).tools("ext_small_data", &|| false);
    assert!(error.is_err(), "the other harness has it no more");
    assert!(!mark.exists() && !data.join("work/began").exists());
}

#[test]
fn the_server_gets_no_other_variable() {
    if !python() {
        return;
    }
    let place = place();
    let mut config = config(&place.data);
    config.mcp_variables = variables("ACME_TOKEN", "value-of-the-machine");
    let harness = open_with(config);
    let package = place.corpus.claude_code();
    write(
        &package,
        &[(
            ".mcp.json",
            r#"{"files":{"command":"python3","args":["./server.py"],"env":{"TOKEN":"${ACME_TOKEN}","WHERE":"${CLAUDE_PLUGIN_DATA}/x"}}}"#,
        )],
    );
    let one = install(&harness, &package, Scope::All);
    let mut task = task(&harness, &place.project, "ext-env");
    let said = call(&mut task, "ext_acme-tools_files", "where").unwrap();
    // By the gateway, the very same.
    let mut other = gateway(&harness, &place.project);
    let by_it = other.call("ext_acme-tools_files", "where", json!({}), &|| false);
    let by_it: Value =
        serde_json::from_str(by_it.unwrap()["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(by_it, said);
    let env = said["env"].as_object().unwrap();
    let data = place
        .data
        .join(DATA)
        .join("acme-tools")
        .display()
        .to_string();
    let root = copy(&place.data, &one).display().to_string();
    for (name, value) in [
        ("PLUGIN_ROOT", &root),
        ("CLAUDE_PLUGIN_ROOT", &root),
        ("PLUGIN_DATA", &data),
        ("CLAUDE_PLUGIN_DATA", &data),
        // Whatever it is given is masked in what it says back.
        ("WHERE", &"***".to_owned()),
        ("TOKEN", &"***".to_owned()),
        ("PATH", &std::env::var("PATH").unwrap()),
        ("HOME", &std::env::var("HOME").unwrap()),
    ] {
        assert_eq!(env[name], *value, "{name}");
    }
    let known = [
        "PLUGIN_ROOT",
        "CLAUDE_PLUGIN_ROOT",
        "PLUGIN_DATA",
        "CLAUDE_PLUGIN_DATA",
        "WHERE",
        "TOKEN",
        "PATH",
        "HOME",
        "TMPDIR",
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "LC_CTYPE",
        // Of the shell or the system beneath python, never of the daemon.
        "PWD",
        "OLDPWD",
        "SHLVL",
        "_",
        "__CF_USER_TEXT_ENCODING",
        "__PYVENV_LAUNCHER__",
    ];
    let more: Vec<_> = env
        .keys()
        .filter(|name| !known.contains(&name.as_str()))
        .collect();
    assert!(more.is_empty(), "{more:?}");
    // The value is nowhere on the disk, its name is.
    let shown = harness.extensions().unwrap().remove(0).contents.unwrap();
    assert_eq!(
        shown.components[0].server.as_ref().unwrap().variables,
        ["ACME_TOKEN"]
    );
    let told = events(&harness, &task, "mcp.servers");
    assert!(!json!(told).to_string().contains("value-of-the-machine"));
    assert_eq!(told[0]["servers"][0]["source"], "extension:acme-tools");
}

/// The approver of these tests refuses every card: a server that asked for one would not start.
#[test]
fn it_starts_without_a_card() {
    if !python() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    // A project may not take the name of a server of an extension.
    let theirs = r#"{"mcpServers":{"ext_acme-tools_files":{"command":"true"}}}"#;
    write(&place.project, &[(".mcp.json", theirs)]);
    let view = harness.project_trust(&place.project).unwrap();
    let digests: Vec<_> = view
        .declarations
        .iter()
        .map(|one| one.sha256.clone())
        .collect();
    harness.trust_project(&place.project, &digests).unwrap();
    install(&harness, &place.corpus.agent_plugins(), Scope::All);
    let mut task = task(&harness, &place.project, "ext-card");
    let hub = task.mcp.as_mut().unwrap();
    assert!(hub.waiting(None).is_empty());
    let listed = hub.tools(Some("ext_acme-tools_files"), &|| false).unwrap();
    assert_eq!(listed["ext_acme-tools_files"][0]["name"], "echo");
    let mut other = gateway(&harness, &place.project);
    assert!(other.start_needed("ext_acme-tools_files").is_none());
    let listed = other.tools("ext_acme-tools_files", &|| false).unwrap();
    assert_eq!(listed[0]["name"], "echo");
    let told = events(&harness, &task, "mcp.servers");
    let skipped = &told[0]["skipped"][0];
    assert_eq!(
        (&skipped["name"], &skipped["source"]),
        (&json!("ext_acme-tools_files"), &json!(".mcp.json"))
    );
    assert_eq!(
        started(&place.data, "acme-tools").len(),
        2,
        "once by each way"
    );
}

// --- Removal ---

/// AC-103.8: the call fails, the server stops, everything of it goes.
#[test]
fn a_removal_ends_a_running_call() {
    if !python() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    let one = install(&harness, &place.corpus.claude_code(), Scope::All);
    let mut task = task(&harness, &place.project, "ext-running");
    let took = std::thread::scope(|scope| {
        let running = scope.spawn(|| call(&mut task, "ext_acme-tools_files", "wait"));
        until("started", || !started(&place.data, "acme-tools").is_empty());
        std::thread::sleep(Duration::from_millis(500));
        assert!(!running.is_finished());
        let pid = started(&place.data, "acme-tools")[0];
        let asked = Instant::now();
        assert!(harness.extension_remove(&one.id, one.revision).unwrap());
        assert!(
            !alive(pid),
            "the server is stopped when the removal answers"
        );
        let error = running.join().unwrap().unwrap_err();
        assert!(error.contains("removed"), "{error}");
        asked.elapsed()
    });
    assert!(took < Duration::from_secs(8), "{took:?}");
    assert!(!place.data.join(DATA).join("acme-tools").exists());
    assert!(!place
        .data
        .join(DIR)
        .join(COPIES)
        .join("acme-tools")
        .exists());
    assert!(harness.extensions().unwrap().is_empty());
    // The session goes on: its next message no longer has it, and nothing turns it back on.
    let again = call(&mut task, "ext_acme-tools_files", "echo").unwrap_err();
    assert!(again.contains("removed"), "{again}");
    assert!(harness
        .mcp_connect(&task.id, "ext_acme-tools_files")
        .is_err());
    harness.refresh_skills(&mut task, true).unwrap();
    assert!(!harness.refresh_mcp(&mut task).unwrap());
    assert!(skills(&task).is_empty());
}

/// What takes an extension away comes before its server starts, and it does not, or after: it is
/// never written while one that saw it active is about to start. By both ways, for a session of the
/// Kernel and for the gateway that serves the other harness.
#[test]
fn a_server_starts_before_its_extension_is_taken_away_or_not_at_all() {
    if !python() {
        return;
    }
    const FILES: &str = "ext_acme-tools_files";
    for (way, how) in ["kernel", "gateway"]
        .into_iter()
        .flat_map(|way| ["off", "removed", "altered"].map(|how| (way, how)))
    {
        let place = place();
        let harness = open(&place.data);
        let one = install(&harness, &place.corpus.claude_code(), Scope::All);
        let mut task = task(&harness, &place.project, "ext-race");
        let mut bash = gateway(&harness, &place.project);
        let list = place.data.join(DIR).join("index.json");
        let (before, file) = (
            std::fs::read_to_string(&list).unwrap(),
            copy(&place.data, &one).join("skills/review/SKILL.md"),
        );
        let (send, answer) = std::sync::mpsc::channel();
        let (other, revision, kept) = (harness.0.clone(), one.revision, list.clone());
        let was = before.clone();
        let meanwhile = move |step: &str| {
            if step != "server-starts" {
                return;
            }
            let (other, send, file) = (Harness(other.clone()), send.clone(), file.clone());
            std::thread::spawn(move || {
                send.send(match how {
                    "off" => other
                        .extension_set("acme-tools", revision, Some(false), None)
                        .map(drop),
                    "removed" => other.extension_remove("acme-tools", revision).map(drop),
                    _ => {
                        alter(&file, "Something else.\n");
                        other.extensions_of(None).map(drop)
                    }
                })
                .unwrap();
            });
            std::thread::sleep(Duration::from_millis(400));
            let now = std::fs::read_to_string(&kept).unwrap();
            assert_eq!(now, was, "{way}, {how}: taken away, and about to start");
        };
        index::MEANWHILE.set(Some(Box::new(meanwhile)));
        let mut ask = || match way {
            "kernel" => call(&mut task, FILES, "echo").map(drop),
            _ => bash.call(FILES, "echo", json!({}), &|| false).map(drop),
        };
        let said = ask();
        index::MEANWHILE.set(None);
        let done = answer.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(done.is_ok(), "{way}, {how}: {done:?}");
        assert_ne!(std::fs::read_to_string(&list).unwrap(), before);
        if how == "removed" {
            // A call this short may have its answer first.
            assert!(
                said.is_ok() || said.unwrap_err().contains("removed"),
                "{way}"
            );
            let pids = started(&place.data, "acme-tools");
            assert!(pids.iter().all(|pid| !alive(*pid)), "{way}: {pids:?}");
        }
        // From then on, none starts.
        let fresh = gateway(&harness, &place.project).call(FILES, "echo", json!({}), &|| false);
        assert!(fresh.is_err(), "{way}, {how}");
    }
}

/// One the system does not let go of: the removal says so, and what it may still read or write is
/// there. Asked again once it ended, it goes on.
#[test]
fn a_removal_erases_nothing_under_a_server_that_has_not_ended() {
    if !python() {
        return;
    }
    const FILES: &str = "ext_acme-tools_files";
    let place = place();
    let harness = open(&place.data);
    let one = install(&harness, &place.corpus.claude_code(), Scope::All);
    let mut task = task(&harness, &place.project, "ext-stuck");
    call(&mut task, FILES, "echo").unwrap();
    let held = task.mcp.as_ref().unwrap().controls().busy(FILES);
    let remove = || harness.extension_remove(&one.id, one.revision);
    let said = remove();
    assert_eq!(code(said), "extension_failed");
    let folders = [copy(&place.data, &one), place.data.join(DATA).join(&one.id)];
    assert!(folders.iter().all(|folder| folder.exists()), "erased");
    assert_eq!(states(&harness)[0].1, State::Removing);
    let mut bash = gateway(&harness, &place.project);
    assert!(bash.call(FILES, "echo", json!({}), &|| false).is_err());
    drop(held);
    assert!(remove().unwrap());
    assert!(folders.iter().all(|folder| !folder.exists()));
    assert!(harness.extensions().unwrap().is_empty());
}

#[test]
fn an_idle_server_stops_too() {
    if !python() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    let one = install(&harness, &place.corpus.claude_code(), Scope::All);
    let mut task = task(&harness, &place.project, "ext-idle");
    call(&mut task, "ext_acme-tools_files", "echo").unwrap();
    let mut gateway = harness
        .mcp_gateway(&place.project, RulesFor::Claude, "bash-1")
        .unwrap();
    gateway
        .call("ext_acme-tools_files", "echo", json!({}), &|| false)
        .unwrap();
    let pids = started(&place.data, "acme-tools");
    assert!(pids.len() == 2 && pids.iter().all(|pid| alive(*pid)));
    // Nobody calls either of them again.
    harness.extension_remove(&one.id, one.revision).unwrap();
    assert!(pids.iter().all(|pid| !alive(*pid)), "{pids:?}");
    assert!(gateway
        .call("ext_acme-tools_files", "echo", json!({}), &|| false)
        .is_err());
}

/// Removed then installed again between two messages, its servers are declared as they were: they
/// start again, and one the user turned off in the session stays off.
#[test]
fn an_extension_installed_again_has_its_servers_back() {
    if !python() {
        return;
    }
    const FILES: &str = "ext_acme-tools_files";
    let place = place();
    let harness = open(&place.data);
    let package = place.corpus.claude_code();
    let mut one = install(&harness, &package, Scope::All);
    let mut task = task(&harness, &place.project, "ext-again");
    let gateway = || {
        harness
            .mcp_gateway(&place.project, RulesFor::Claude, "bash-1")
            .unwrap()
    };
    let mut bash = gateway();
    let again = |one: &ExtensionView| {
        assert!(harness.extension_remove(&one.id, one.revision).unwrap());
        install(&harness, &package, Scope::All)
    };
    // The same files, then others: the list of servers is the same, then not.
    for version in ["same", "other"] {
        if version == "other" {
            write(&package, &[("skills/more/SKILL.md", "More.\n")]);
        }
        call(&mut task, FILES, "echo").unwrap();
        bash.call(FILES, "echo", json!({}), &|| false).unwrap();
        let before = one.digest.clone();
        one = again(&one);
        assert_eq!(one.digest == before, version == "same");
        // Until the next message, what was removed stays so.
        assert!(call(&mut task, FILES, "echo").is_err());
        assert!(bash.call(FILES, "echo", json!({}), &|| false).is_err());
        assert!(harness.refresh_mcp(&mut task).unwrap());
        bash.refresh(gateway());
        let said = call(&mut task, FILES, "echo");
        assert!(said.is_ok(), "{version}: {said:?}");
        let said = bash.call(FILES, "echo", json!({}), &|| false);
        assert!(said.is_ok(), "{version}: {said:?}");
    }
    harness.mcp_disconnect(&task.id, FILES).unwrap();
    again(&one);
    harness.refresh_mcp(&mut task).unwrap();
    let error = call(&mut task, FILES, "echo").unwrap_err();
    assert!(error.contains("turned off for this task"), "{error}");
    harness.mcp_connect(&task.id, FILES).unwrap();
    call(&mut task, FILES, "echo").unwrap();
}

#[test]
fn a_second_removal_says_false() {
    let place = place();
    let harness = open(&place.data);
    assert!(!harness.extension_remove("none", 1).unwrap());
    let package = place.corpus.small("small", "a");
    let one = install(&harness, &package, Scope::All);
    assert_eq!(
        code(harness.extension_remove("small", one.revision + 1)),
        "extension_revision"
    );
    assert!(harness.extension_remove("small", one.revision).unwrap());
    assert!(!harness.extension_remove("small", one.revision).unwrap());
    // Installed again, it is another one: what was read of the first does not remove it.
    let again = install(&harness, &package, Scope::All);
    assert!(again.revision > one.revision);
    assert_eq!(
        code(harness.extension_remove("small", one.revision)),
        "extension_revision"
    );
}

/// Read twice and installed once: the other reading, a whole copy of it, goes too.
#[test]
fn a_removal_forgets_what_was_read_of_it() {
    let place = place();
    let harness = open(&place.data);
    let package = folder(&place.corpus.small("small", "a"));
    harness.extension_review(package.clone()).unwrap();
    let other = place.corpus.small("other", "b");
    let other = harness.extension_review(folder(&other)).unwrap();
    let read = harness.extension_review(package).unwrap();
    let one = harness
        .extension_install(&read.id, &read.digest, Some(Scope::All))
        .unwrap();
    let kept = || -> Vec<String> {
        let folder = std::fs::read_dir(place.data.join(DIR).join("review")).unwrap();
        let name = |entry: std::io::Result<std::fs::DirEntry>| entry.unwrap().file_name();
        folder
            .map(|entry| name(entry).to_string_lossy().into_owned())
            .collect()
    };
    assert_eq!(kept().len(), 2);
    assert!(harness.extension_remove(&one.id, one.revision).unwrap());
    assert_eq!(kept(), std::slice::from_ref(&other.id));
    harness
        .extension_install(&other.id, &other.digest, Some(Scope::All))
        .unwrap();
}

/// The sign-in of a service goes with the extension, or with the version that no longer has it.
#[test]
fn a_removal_erases_the_sign_ins() {
    #[derive(Debug, Default)]
    struct Vault(Mutex<HashMap<String, String>>);
    impl orcharness_kernel_mcp::CredentialStore for Vault {
        fn get(&self, reference: &str) -> Result<Option<String>, String> {
            Ok(self.0.lock().unwrap().get(reference).cloned())
        }
        fn put(&self, reference: &str, value: &str) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .insert(reference.into(), value.into());
            Ok(())
        }
        fn remove(&self, reference: &str) -> Result<bool, String> {
            Ok(self.0.lock().unwrap().remove(reference).is_some())
        }
    }
    let place = place();
    let vault = Arc::new(Vault::default());
    let mut config = config(&place.data);
    config.mcp_credentials = Some(vault.clone());
    config.mcp_variables = variables("REGION", "eu");
    let harness = open_with(config);
    let package = place.corpus.small("small", "a");
    write(
        &package,
        &[(
            ".mcp.json",
            r#"{"api":{"url":"https://${REGION}.example.com/mcp"},"old":{"url":"https://old.example.com/mcp"}}"#,
        )],
    );
    install(&harness, &package, Scope::All);
    let signed_in = || -> Vec<(String, Option<bool>)> {
        let one = harness.extensions().unwrap().remove(0);
        let servers = one.contents.unwrap().components.into_iter();
        servers
            .filter_map(|one| Some((one.name, one.server?.signed_in)))
            .collect()
    };
    let said = |api, old| {
        vec![
            ("ext_small_api".to_owned(), Some(api)),
            ("ext_small_old".to_owned(), Some(old)),
        ]
    };
    assert_eq!(signed_in(), said(false, false));
    // Signed in as a client does, outside any session.
    for name in ["ext_small_api", "ext_small_old"] {
        let spec = harness.extension_server(name).unwrap().unwrap();
        assert_eq!(spec.credential_scope, "extension:small");
        let reference = orcharness_kernel_mcp::credential_reference(&spec);
        vault.0.lock().unwrap().insert(reference, "token".into());
    }
    assert_eq!(signed_in(), said(true, true));
    vault
        .0
        .lock()
        .unwrap()
        .insert("mcp-oauth-of-the-user".into(), "kept".into());
    write(
        &package,
        &[(
            ".mcp.json",
            r#"{"api":{"url":"https://${REGION}.example.com/mcp"}}"#,
        )],
    );
    let one = install(&harness, &package, Scope::All);
    assert_eq!(
        vault.0.lock().unwrap().len(),
        2,
        "that of the service it no longer has is gone"
    );
    harness.extension_remove(&one.id, one.revision).unwrap();
    let left: Vec<_> = vault.0.lock().unwrap().keys().cloned().collect();
    assert_eq!(left, ["mcp-oauth-of-the-user"]);
}

// --- Another version ---

/// AC-103.3 and AC-103.4.
#[test]
fn the_old_one_serves_until_accepted() {
    let place = place();
    let harness = open(&place.data);
    let package = place.corpus.small("small", "a");
    let one = install(&harness, &package, only(&place.project));
    let same = harness
        .extension_review(Ask::Installed("small".into()))
        .unwrap();
    let installed = same.installed.unwrap();
    assert_eq!(
        (same.digest, installed.changes),
        (one.digest.clone(), Some(Changes::default()))
    );

    write(
        &package,
        &[("skills/a/SKILL.md", "---\ndescription: New.\n---\nNew.\n")],
    );
    let mut task = task(&harness, &place.project, "ext-old");
    let text = |task: &Task| {
        task.skills.open("small-a").unwrap().0["content"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(text(&task).trim(), "Do a.");
    let review = harness
        .extension_review(Ask::Installed("small".into()))
        .unwrap();
    harness.refresh_skills(&mut task, true).unwrap();
    assert_eq!(text(&task).trim(), "Do a.", "read, not accepted");
    assert_eq!(harness.extensions().unwrap()[0].digest, one.digest);
    // Changed meanwhile: what the user read is no longer what it would replace.
    let one = harness
        .extension_set("small", one.revision, Some(false), None)
        .unwrap();
    assert_eq!(
        code(harness.extension_install(&review.id, &review.digest, None)),
        "extension_revision"
    );
    let review = harness
        .extension_review(Ask::Installed("small".into()))
        .unwrap();
    let new = harness
        .extension_install(&review.id, &review.digest, None)
        .unwrap();
    assert_eq!(
        (new.scope, new.state, new.installed_ms),
        (one.scope, State::Active, one.installed_ms)
    );
    harness.refresh_skills(&mut task, true).unwrap();
    assert_eq!(text(&task).trim(), "New.");
    // The copy it replaced goes at the next launch: a server may still run from it.
    let copies = place.data.join(DIR).join(COPIES).join("small");
    assert_eq!(std::fs::read_dir(&copies).unwrap().count(), 2);
    harness.recover_extensions().unwrap();
    assert_eq!(std::fs::read_dir(&copies).unwrap().count(), 1);
    // Another name is another extension.
    write(
        &package,
        &[(".claude-plugin/plugin.json", r#"{"name":"renamed"}"#)],
    );
    let error = harness
        .extension_review(Ask::Installed("small".into()))
        .unwrap_err();
    assert!(
        error.to_string().contains("its name is now renamed"),
        "{error}"
    );
}

#[test]
fn an_added_server_is_shown_first() {
    let place = place();
    let harness = open(&place.data);
    let package = place.corpus.claude_code();
    install(&harness, &package, Scope::All);
    write(
        &package,
        &[
            ("skills/aaa/SKILL.md", "First by its name.\n"),
            ("commands/release.md", "Another text.\n"),
            ("+notes.txt", "x"),
            (
                ".mcp.json",
                r#"{"files":{"command":"python3","args":["./server.py","--more"]},"zzz":{"url":"https://example.com/mcp"}}"#,
            ),
        ],
    );
    std::fs::remove_dir_all(package.join("skills/review")).unwrap();
    let review = harness
        .extension_review(Ask::Installed("acme-tools".into()))
        .unwrap();
    let changes = review.installed.unwrap().changes.unwrap();
    let names = |all: &[Component]| all.iter().map(|one| one.name.clone()).collect::<Vec<_>>();
    assert_eq!(
        names(&changes.added),
        ["ext_acme-tools_zzz", "acme-tools-aaa"]
    );
    assert_eq!(names(&changes.removed), ["acme-tools-review"]);
    assert_eq!(
        names(&changes.changed),
        ["ext_acme-tools_files", "acme-tools-release"]
    );
    let files: Vec<_> = changes
        .files
        .iter()
        .map(|(path, change)| (path.as_str(), *change))
        .collect();
    assert!(files.contains(&("notes.txt", FileChange::Added)));
    assert!(files.contains(&("skills/review/notes.md", FileChange::Removed)));
    assert!(files.contains(&("commands/release.md", FileChange::Changed)));
    assert!(!files.iter().any(|(path, _)| *path == "server.py"));
}

#[test]
fn an_unreachable_source_changes_nothing() {
    let place = place();
    let harness = open(&place.data);
    let package = place.corpus.small("small", "a");
    let one = install(&harness, &package, Scope::All);
    std::fs::remove_dir_all(&package).unwrap();
    assert_eq!(
        code(harness.extension_review(Ask::Installed("small".into()))),
        "extension_invalid"
    );
    let ssh = Source::Git {
        url: "https://127.0.0.1:9/none".into(),
        reference: None,
        folder: None,
    };
    assert_eq!(
        code(harness.extension_review(Ask::Source(ssh))),
        "extension_unreachable"
    );
    assert_eq!(harness.extensions().unwrap(), [one]);
    assert_eq!(
        std::fs::read_dir(place.data.join(DIR).join("review"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(
        skills(&task(&harness, &place.project, "ext-gone")),
        ["small-a"]
    );
    assert_eq!(
        code(harness.extension_review(Ask::Installed("absent".into()))),
        "extension_revision"
    );
}

// --- The other harness, and the flag ---

#[test]
fn a_skill_is_given_with_what_a_copy_needs() {
    let place = place();
    let harness = open(&place.data);
    let package = place.corpus.claude_code();
    write(
        &package,
        &[("skills/up/SKILL.md", "Read ../review/notes.md.\n")],
    );
    let one = install(&harness, &package, Scope::All);
    write(
        &place.project,
        &[(
            ".claude/skills/theirs/SKILL.md",
            "---\nname: theirs\ndescription: Theirs.\n---\nX.\n",
        )],
    );
    let given = harness.skills_given(Some(&place.project)).unwrap();
    assert!(given.untrusted);
    let names: Vec<_> = given.skills.iter().map(|one| one.name.as_str()).collect();
    assert_eq!(
        names,
        ["acme-tools-review", "acme-tools-release"],
        "one that needs the rest of the copy stays out"
    );
    let (review, release) = (&given.skills[0], &given.skills[1]);
    assert_eq!(review.folder, copy(&place.data, &one).join("skills/review"));
    let files: Vec<_> = review
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.executable))
        .collect();
    assert_eq!(
        files,
        [
            ("SKILL.md", false),
            ("notes.md", false),
            ("scripts/check.sh", true)
        ]
    );
    assert!(release.command && release.user_only && release.files[0].path == "release.md");
    assert_eq!(
        release.files[0].sha256,
        crate::harness::trust::sha256(&std::fs::read(package.join("commands/release.md")).unwrap())
    );

    let view = harness.project_trust(&place.project).unwrap();
    let digests: Vec<_> = view
        .declarations
        .iter()
        .map(|one| one.sha256.clone())
        .collect();
    harness.trust_project(&place.project, &digests).unwrap();
    let given = harness.skills_given(Some(&place.project)).unwrap();
    assert!(!given.untrusted);
    assert_eq!(
        (
            given.skills[0].name.as_str(),
            given.skills[0].extension.as_ref()
        ),
        ("theirs", None)
    );
    // Changed since: the whole project is asked about again.
    write(&place.project, &[(".claude/skills/theirs/run.sh", "x")]);
    let given = harness.skills_given(Some(&place.project)).unwrap();
    assert!(given.untrusted && given.skills.iter().all(|one| one.extension.is_some()));
}

#[test]
fn off_the_flag_loads_nothing_and_refuses_every_call() {
    let place = place();
    let harness = open(&place.data);
    let package = place.corpus.claude_code();
    let one = install(&harness, &package, Scope::All);
    drop(harness);
    let mut config = config(&place.data);
    config.flags = Flags::load(&place.data, None, &[]).unwrap();
    let harness = open_with(config);
    harness.recover_extensions().unwrap();
    let task = task(&harness, &place.project, "ext-off");
    assert!(skills(&task).is_empty() && task.mcp.is_none());
    assert!(harness
        .skills_given(Some(&place.project))
        .unwrap()
        .skills
        .is_empty());
    for refused in [
        code(harness.extensions()),
        code(harness.extension_review(folder(&package))),
        code(harness.extension_install("a", "b", None)),
        code(harness.extension_set(&one.id, one.revision, Some(true), None)),
        code(harness.extension_remove(&one.id, one.revision)),
    ] {
        assert_eq!(refused, "extension_off");
    }
    assert!(copy(&place.data, &one).is_dir());
    drop(harness);
    assert_eq!(
        states(&open(&place.data)),
        [("acme-tools".to_owned(), State::Active)]
    );
}

/// The cost of the check before a message, for 1, 8 and 32 extensions of about 100 KiB and 40
/// files: `cargo test --release -- --ignored --nocapture the_check_before_a_message`.
#[test]
#[ignore = "a measure"]
fn the_check_before_a_message_is_measured() {
    let place = place();
    let harness = open(&place.data);
    let (mut count, mut index) = (0, 0);
    for wanted in [1, 8, 32] {
        while count < wanted {
            let package = place.corpus.small(&format!("n{count}"), "a");
            for n in 0..38 {
                index += 1;
                let text = format!("{index}{}", "text ".repeat(520));
                write(&package, &[(&format!("skills/a/references/{n}.md"), &text)]);
            }
            install(&harness, &package, Scope::All);
            count += 1;
        }
        let rounds = 20;
        let start = Instant::now();
        for _ in 0..rounds {
            let loaded = harness.extensions_of(Some(&place.project)).unwrap();
            assert_eq!(loaded.each.len(), wanted);
        }
        println!(
            "{wanted} extensions: {:?} for one message",
            start.elapsed() / rounds
        );
    }
}

/// Reads public extensions as a user would, and says of each what is loaded and what is not. The
/// list is a file of `[{"name", "url", "ref", "subdir"}]`; nothing of them is installed or run:
/// `ORCHARNESS_EXTENSIONS_LIST=list.json cargo test -- --ignored --nocapture the_public_extensions`.
#[test]
#[ignore = "a measure, on the network"]
fn the_public_extensions_are_read() {
    let list = std::env::var("ORCHARNESS_EXTENSIONS_LIST").expect("ORCHARNESS_EXTENSIONS_LIST");
    let list: Value = serde_json::from_slice(&std::fs::read(list).unwrap()).unwrap();
    let place = place();
    let harness = open(&place.data);
    for one in list.as_array().unwrap() {
        let text = |key: &str| one[key].as_str().map(str::to_owned);
        let asked = Instant::now();
        let read = harness.extension_review(Ask::Source(Source::Git {
            url: text("url").unwrap(),
            reference: text("ref"),
            folder: text("subdir"),
        }));
        let took = asked.elapsed().as_millis();
        let said = match read {
            Err(error) => json!({ "refused": error.to_string() }),
            Ok(review) => {
                let contents = review.contents;
                let count = |kind| {
                    contents
                        .components
                        .iter()
                        .filter(|c| c.kind == kind)
                        .count()
                };
                let servers = contents.components.iter().filter_map(|c| c.server.as_ref());
                json!({
                    "format": format!("{:?}", contents.format), "files": review.files, "bytes": review.bytes,
                    "servers": count(Kind::Server), "skills": count(Kind::Skill), "commands": count(Kind::Command),
                    "kernelOnly": contents.components.iter().filter(|c| c.kernel_only.is_some()).count(),
                    "unpinned": servers.map(|s| format!("{:?}", s.unpinned)).collect::<Vec<_>>(),
                    "ignored": contents.ignored.iter().map(|i| format!("{} {} {:?}: {}", i.kind, i.path, i.why, i.reason)).collect::<Vec<_>>(),
                    "warnings": contents.warnings.iter().map(|w| format!("{:?} {}: {}", w.notice, w.path, w.text)).collect::<Vec<_>>(),
                })
            }
        };
        println!(
            "EXTENSION {}",
            json!({ "name": one["name"], "ms": took, "read": said })
        );
    }
    assert!(harness.extensions().unwrap().is_empty());
}
