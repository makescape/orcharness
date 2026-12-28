//! Rights by folder (`rootAttributionProtocol`): a session in several repositories, each
//! written on approval of its own. Real kernels in the real sandbox, real repositories.
use crate::support::*;
use orcharness_kernel::harness::{
    placement::Placement, root_id, Identity, RootOutcome, RootRefusal, RootState, RulesFor,
    PRIMARY_ROOT,
};
use orcharness_kernel::permissions::{Answer, Approver, Card, Decision, PermissionMode, Scope};
use orcharness_kernel::{Harness, Task};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The user, who approves the folders they were told to, and may act while a card is open.
#[derive(Default)]
struct User {
    allowed: Mutex<Vec<PathBuf>>,
    scope: Mutex<Option<Scope>>,
    meanwhile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    cards: Mutex<Vec<Card>>,
}

impl User {
    fn allow(&self, folders: &[&Path]) {
        *self.allowed.lock().unwrap() = folders.iter().map(|f| f.to_path_buf()).collect();
    }

    /// The folder and the file of each card since the last call.
    fn asked(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.cards.lock().unwrap())
            .into_iter()
            .map(|card| {
                let root = card.root.expect("a card of this session names its folder");
                assert_eq!(card.input["rootId"], root.id.as_str());
                let name = Path::new(&root.path).file_name().unwrap().to_string_lossy();
                assert!(
                    card.summary.ends_with(&format!("in the folder {name}")),
                    "{}",
                    card.summary
                );
                assert!(!root.primary);
                (root.path, card.input["path"].as_str().unwrap().to_owned())
            })
            .collect()
    }
}

impl Approver for User {
    fn decide(&self, card: &Card) -> Answer {
        self.cards.lock().unwrap().push(card.clone());
        if let Some(act) = self.meanwhile.lock().unwrap().take() {
            act();
        }
        let root = card.root.as_ref().map(|root| PathBuf::from(&root.path));
        let known = self.allowed.lock().unwrap();
        match root.is_some_and(|root| known.contains(&root)) {
            true => allow(self.scope.lock().unwrap().unwrap_or(Scope::Once)),
            false => Decision::Deny {
                reason: "not in this folder".into(),
            }
            .into(),
        }
    }
}

struct Bench {
    dir: tempfile::TempDir,
    project: PathBuf,
    client: PathBuf,
    docs: PathBuf,
    user: Arc<User>,
    harness: Harness,
}

const TASK: &str = "desk-roots";

impl Bench {
    fn new() -> Option<Self> {
        python()?;
        let dir = tempdir();
        let at = |name: &str| {
            let made = repo(&dir.path().join(name));
            fs::create_dir(made.join("src")).unwrap();
            fs::write(made.join("src/index.rs"), format!("// {name}\n")).unwrap();
            git(&made, &["add", "."]);
            git(&made, &["commit", "-q", "-m", "index"]);
            orcharness_kernel_platform::canonicalize(&made).unwrap()
        };
        let (project, client, docs) = (at("api"), at("client"), at("docs"));
        let user = Arc::new(User::default());
        let harness = harness(dir.path(), user.clone(), Arc::new(Collect::default()));
        Some(Self {
            dir,
            project,
            client,
            docs,
            user,
            harness,
        })
    }

    fn start(&self) -> Task {
        let folders = [self.client.clone(), self.docs.clone()];
        let grants = self
            .harness
            .extra_directories(&self.project, PermissionMode::Auto, &folders)
            .unwrap()
            .into_iter()
            .map(|grant| grant.asked())
            .collect();
        self.harness
            .create_task_with_directories(
                &self.project,
                TASK,
                Placement::Folder,
                PermissionMode::Auto,
                Identity::default(),
                grants,
            )
            .unwrap()
    }

    /// `orcharness.write_file` from a cell: what it returned, or its refusal.
    fn write(&self, task: &mut Task, path: &Path, text: &str) -> String {
        let code = format!(
            "try:\n    said = orcharness.write_file({:?}, {text:?})\nexcept Exception as e:\n    said = 'refused: ' + str(e)\nstr(said)",
            path.display().to_string()
        );
        cell(&self.harness, task, &code)["value"].to_string()
    }

    fn id(&self, folder: &Path) -> String {
        let views = self.harness.session_roots(TASK).unwrap().unwrap();
        let named = views.iter().find(|v| Path::new(&v.name.path) == folder);
        named.unwrap().name.id.clone()
    }

    fn seq(&self, id: &str) -> i64 {
        let views = self.harness.session_roots(TASK).unwrap().unwrap();
        views.iter().find(|v| v.name.id == id).unwrap().seq
    }

    fn files(&self, folder: &Path) -> Vec<(String, bool)> {
        let id = self.id(folder);
        let views = self.harness.session_roots(TASK).unwrap().unwrap();
        let view = views.into_iter().find(|v| v.name.id == id).unwrap();
        view.files
            .into_iter()
            .map(|f| (f.path, f.drifted))
            .collect()
    }
}

fn index(folder: &Path) -> String {
    fs::read_to_string(folder.join("src/index.rs")).unwrap()
}

/// Two repositories with the same path: an approval for one writes in that one alone, the
/// project is written as ever, and no process of the task reaches the others by itself.
#[test]
fn an_approval_writes_in_the_folder_it_names_and_no_other() {
    let Some(bench) = Bench::new() else { return };
    let mut task = bench.start();
    let note = task.project_context(RulesFor::Codex).unwrap();
    assert!(note.contains("approves each file"), "{note}");
    assert!(note.contains(bench.client.to_str().unwrap()), "{note}");
    // Read, never written, by the cell and by what it starts.
    for folder in [&bench.client, &bench.docs] {
        let target = folder.join("src/index.rs");
        let code = format!(
            "import subprocess\ntext = open({0:?}).read()\ntry:\n    open({0:?}, 'w').write('x')\n    done = 'written'\nexcept OSError:\n    done = 'denied'\nran = subprocess.run(['/bin/sh', '-c', 'echo x > \"$0\"', {0:?}], capture_output=True).returncode\n(text, done, ran != 0)",
            target.display().to_string()
        );
        let read = cell(&bench.harness, &mut task, &code)["value"].to_string();
        assert!(read.contains("'denied', True"), "{read}");
    }
    assert!(bench.user.asked().is_empty());

    bench.user.allow(&[&bench.client]);
    let wrote = bench.write(&mut task, &bench.client.join("src/index.rs"), "// A\n");
    assert!(wrote.contains("'root': "), "{wrote}");
    let refused = bench.write(&mut task, &bench.docs.join("src/index.rs"), "// B\n");
    assert!(refused.contains("not in this folder"), "{refused}");
    assert_eq!(index(&bench.client), "// A\n");
    assert_eq!(index(&bench.docs), "// docs\n");
    assert_eq!(index(&bench.project), "// api\n");
    let of = |folder: &Path| (folder.display().to_string(), "src/index.rs".to_owned());
    assert_eq!(bench.user.asked(), [of(&bench.client), of(&bench.docs)]);

    // The project, as in any Auto session: no card, by its relative path.
    bench.write(&mut task, Path::new("src/index.rs"), "// project\n");
    assert_eq!(index(&bench.project), "// project\n");
    assert!(bench.user.asked().is_empty());
    assert_eq!(bench.files(&bench.client), [("src/index.rs".into(), false)]);
    assert!(bench.files(&bench.docs).is_empty());
    let views = bench.harness.session_roots(TASK).unwrap().unwrap();
    assert_eq!(views[0].name.id, PRIMARY_ROOT);
    let kept = |copy: &Option<PathBuf>| fs::read(copy.as_ref().unwrap()).unwrap();
    assert_eq!(kept(&views[1].files[0].before), b"// client\n");
    assert_eq!(kept(&views[1].files[0].after), b"// A\n");
    bench.harness.close_task(task).unwrap();
}

/// An answer given for the rest of the task holds in one folder: the other one still asks.
#[test]
fn a_grant_for_the_task_stays_in_its_folder() {
    let Some(bench) = Bench::new() else { return };
    let mut task = bench.start();
    bench.user.allow(&[&bench.client]);
    *bench.user.scope.lock().unwrap() = Some(Scope::Task);
    bench.write(&mut task, &bench.client.join("one.txt"), "1\n");
    assert_eq!(bench.user.asked().len(), 1);
    bench.write(&mut task, &bench.client.join("new/two.txt"), "2\n");
    assert!(bench.user.asked().is_empty());
    assert_eq!(fs::read(bench.client.join("new/two.txt")).unwrap(), b"2\n");
    let refused = bench.write(&mut task, &bench.docs.join("one.txt"), "1\n");
    assert!(refused.contains("not in this folder"), "{refused}");
    assert_eq!(bench.user.asked().len(), 1);
    assert!(!bench.docs.join("one.txt").exists());
    bench.harness.close_task(task).unwrap();
}

/// What the task did in A goes back, B keeps its own, and the rights are the same once the
/// session is opened again.
#[test]
fn one_folder_is_taken_back_and_the_rights_outlive_the_session() {
    let Some(bench) = Bench::new() else { return };
    let mut task = bench.start();
    bench.user.allow(&[&bench.client, &bench.docs]);
    for folder in [&bench.client, &bench.docs] {
        bench.write(&mut task, &folder.join("src/index.rs"), "// first\n");
        bench.write(&mut task, &folder.join("src/index.rs"), "// second\n");
        bench.write(&mut task, &folder.join("made/here.txt"), "new\n");
    }
    let (client, docs) = (bench.id(&bench.client), bench.id(&bench.docs));
    assert_ne!(client, docs);
    let seen = bench.seq(&client);
    let refused = |outcome: RootOutcome| match outcome {
        RootOutcome::Refused { code, paths, .. } => (code, paths),
        done => panic!("{done:?}"),
    };
    // Seen before the last write, or the project: nothing.
    let stale = bench.harness.restore_root(TASK, &client, seen - 1, "k0");
    assert_eq!(refused(stale.unwrap()).0, RootRefusal::Changed);
    let project = bench.harness.restore_root(TASK, PRIMARY_ROOT, 0, "k0");
    assert_eq!(refused(project.unwrap()).0, RootRefusal::UnknownRoot);

    let done = bench
        .harness
        .restore_root(TASK, &client, seen, "k1")
        .unwrap();
    let RootOutcome::Restored(receipt) = done.clone() else {
        panic!("{done:?}")
    };
    assert_eq!(receipt.files, ["made/here.txt", "src/index.rs"]);
    assert_eq!(index(&bench.client), "// client\n");
    assert!(!bench.client.join("made").exists());
    assert_eq!(git(&bench.client, &["status", "--porcelain"]), "");
    assert_eq!(index(&bench.docs), "// second\n");
    assert!(bench.docs.join("made/here.txt").exists());
    // Told to the model with its next message, once.
    let told = |task: &mut Task| {
        let mut engine = crate::checkpoints::Listening::cells(&["1"]);
        bench.harness.run_turn(task, "Go on", &mut engine).unwrap();
        engine.1.concat()
    };
    assert!(told(&mut task).contains("the user took back every change"));
    assert!(!told(&mut task).contains("the user took back every change"));
    bench.harness.close_task(task).unwrap();
    bench.user.asked();

    let mut task = bench.harness.reopen_task(TASK).unwrap().task;
    // The answer was lost: the same key reads the receipt, and touches nothing.
    fs::write(bench.client.join("src/index.rs"), "// mine\n").unwrap();
    let again = bench
        .harness
        .restore_root(TASK, &client, seen, "k1")
        .unwrap();
    assert_eq!(again, done);
    assert_eq!(index(&bench.client), "// mine\n");
    assert_eq!(bench.files(&bench.docs).len(), 2);
    // Still asked in one, still closed to the cell in both.
    bench.user.allow(&[&bench.docs]);
    let no = bench.write(&mut task, &bench.client.join("src/index.rs"), "// again\n");
    assert!(no.contains("not in this folder"), "{no}");
    let yes = bench.write(&mut task, &bench.docs.join("src/index.rs"), "// third\n");
    assert!(yes.contains("'root': "), "{yes}");
    assert_eq!(bench.user.asked().len(), 2);
    assert_eq!(index(&bench.client), "// mine\n");
    assert_eq!(index(&bench.docs), "// third\n");

    // The user's own change is never undone with the task's.
    fs::write(bench.docs.join("made/here.txt"), "mine\n").unwrap();
    let at = bench.seq(&docs);
    let kept = refused(bench.harness.restore_root(TASK, &docs, at, "k2").unwrap());
    assert_eq!(
        kept,
        (RootRefusal::Drifted, vec!["made/here.txt".to_owned()])
    );
    assert_eq!(index(&bench.docs), "// third\n");
    bench.harness.close_task(task).unwrap();
    // Deleted with the session, and the folders of the user are left alone.
    let blobs = bench.dir.path().join("data/root-blobs").join(TASK);
    assert!(blobs.is_dir());
    bench.harness.delete_task(TASK).unwrap();
    assert!(!blobs.exists());
    assert_eq!(index(&bench.docs), "// third\n");
}

/// A folder removed or replaced meanwhile refuses its writes, card open or not. The other
/// one goes on, in this session and once it is opened again.
#[test]
fn a_folder_gone_refuses_its_cards_and_leaves_the_other_alone() {
    let Some(bench) = Bench::new() else { return };
    let mut task = bench.start();
    bench.user.allow(&[&bench.client, &bench.docs]);
    let aside = bench.client.with_file_name("aside");
    let (from, to) = (bench.client.clone(), aside.clone());
    *bench.user.meanwhile.lock().unwrap() = Some(Box::new(move || {
        fs::rename(&from, &to).unwrap();
        fs::create_dir_all(from.join("src")).unwrap();
        fs::write(from.join("src/index.rs"), "// someone else\n").unwrap();
    }));
    let refused = bench.write(&mut task, &bench.client.join("src/index.rs"), "// A\n");
    assert!(refused.contains("refused: "), "{refused}");
    assert_eq!(index(&bench.client), "// someone else\n");
    assert_eq!(index(&aside), "// client\n");
    assert_eq!(bench.user.asked().len(), 1);
    // No card at all from then on.
    let refused = bench.write(&mut task, &bench.client.join("src/index.rs"), "// A\n");
    assert!(refused.contains("another folder is at"), "{refused}");
    assert!(bench.user.asked().is_empty());
    bench.write(&mut task, &bench.docs.join("src/index.rs"), "// B\n");
    assert_eq!(index(&bench.docs), "// B\n");
    bench.harness.close_task(task).unwrap();

    let mut task = bench.harness.reopen_task(TASK).unwrap().task;
    let states: Vec<_> = bench.harness.session_roots(TASK).unwrap().unwrap();
    let states: Vec<_> = states.iter().map(|view| view.state).collect();
    use RootState::{Present, Replaced};
    assert_eq!(states, [Present, Replaced, Present]);
    // Nor does a cell read the folder that took its place.
    let read = format!(
        "try:\n    said = open({:?}).read()\nexcept OSError:\n    said = 'denied'\nsaid",
        bench.client.join("src/index.rs").display().to_string()
    );
    if cfg!(target_os = "macos") {
        let said = cell(&bench.harness, &mut task, &read)["value"].to_string();
        assert!(said.contains("denied"), "{said}");
    }
    bench.write(&mut task, &bench.docs.join("src/index.rs"), "// C\n");
    assert_eq!(index(&bench.docs), "// C\n");
    bench.harness.close_task(task).unwrap();
}

/// What the card showed is what is replaced, and only an ordinary file beneath the folder.
#[test]
fn a_changed_file_and_a_path_that_leads_elsewhere_are_refused() {
    let Some(bench) = Bench::new() else { return };
    let mut task = bench.start();
    bench
        .user
        .allow(&[&bench.client, &bench.docs, &bench.project]);
    let target = bench.client.join("src/index.rs");
    let mine = target.clone();
    *bench.user.meanwhile.lock().unwrap() =
        Some(Box::new(move || fs::write(mine, "// mine\n").unwrap()));
    let refused = bench.write(&mut task, &target, "// A\n");
    assert!(refused.contains("changed in"), "{refused}");
    assert_eq!(index(&bench.client), "// mine\n");
    assert_eq!(bench.user.asked().len(), 1);

    let outside = bench.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("file"), "outside\n").unwrap();
    std::os::unix::fs::symlink(&outside, bench.client.join("link")).unwrap();
    fs::hard_link(outside.join("file"), bench.client.join("twin")).unwrap();
    let nested = bench.client.join("sub/.git");
    fs::create_dir_all(&nested).unwrap();
    for path in [
        bench.client.join(".git/config"),
        bench.client.join(".GIT/hooks/pre-commit"),
        nested.join("config"),
        bench.client.join(".env"),
        bench.client.join("sub/.env.local"),
        bench.client.join("link/file"),
        bench.client.join("twin"),
        bench.client.join("src"),
        outside.join("file"),
        bench.dir.path().join("elsewhere.txt"),
        PathBuf::from(format!("{}/../../outside/file", bench.client.display())),
    ] {
        let refused = bench.write(&mut task, &path, "x\n");
        assert!(refused.contains("refused: "), "{path:?}: {refused}");
    }
    assert!(bench.user.asked().is_empty(), "refused without a card");
    assert_eq!(fs::read(outside.join("file")).unwrap(), b"outside\n");
    assert_eq!(git(&bench.client, &["config", "core.autocrlf"]), "false");
    assert!(bench.files(&bench.client).is_empty());

    // Plan writes nowhere, and full access is not for such a session.
    assert!(bench
        .harness
        .set_mode(&mut task, PermissionMode::Full)
        .is_err());
    bench
        .harness
        .set_mode(&mut task, PermissionMode::Plan)
        .unwrap();
    let refused = bench.write(&mut task, &bench.docs.join("src/index.rs"), "// B\n");
    assert!(refused.contains("refused: "), "{refused}");
    assert_eq!(index(&bench.docs), "// docs\n");
    assert!(bench.user.asked().is_empty());
    bench.harness.close_task(task).unwrap();
}

/// A grant kept as before carries no right by folder, and tells nothing of its writes.
#[test]
fn a_session_with_folders_written_directly_has_no_attribution() {
    let Some(bench) = Bench::new() else { return };
    let folders = [bench.client.clone()];
    let grants = bench
        .harness
        .extra_directories(&bench.project, PermissionMode::Auto, &folders)
        .unwrap();
    assert!(!grants[0].is_asked());
    assert!(root_id(&grants[0]).starts_with("x-"));
    let task = bench
        .harness
        .create_task_with_directories(
            &bench.project,
            TASK,
            Placement::Folder,
            PermissionMode::Auto,
            Identity::default(),
            grants,
        )
        .unwrap();
    assert!(bench.harness.session_roots(TASK).unwrap().is_none());
    bench.harness.close_task(task).unwrap();
}
