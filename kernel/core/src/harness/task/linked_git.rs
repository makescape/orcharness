//! A linked git worktree worked in place (one the client made with `git worktree add`):
//! what its kernel reads of the repository it belongs to.
//!
//! Its `.git` is a file that names a folder of the project's `.git`, which lies outside the
//! session's folder: denied, git found no repository there, and the model asked the user
//! for each `git status`. That directory is readable to the kernel, as a worktree task's
//! is, and never writable.
use super::{Harness, HarnessError, Task};
use crate::engine_env::SecretValue;
use crate::harness::fs::read_beneath;
use crate::harness::secrets::MAX_FILE_BYTES;
use crate::secret_values::forms::MIN_FORM_CHARS;
use orcharness_kernel_python::DirectoryGrant;
use orcharness_kernel_sandbox as sandbox;
use std::path::{Path, PathBuf};

/// Told beside [`super::GIT_READ_ONLY_NOTE`] to a session in place in a linked worktree.
pub(super) const IN_PLACE_NOTE: &str = "This folder is a linked worktree of a repository whose git directory lies \
outside it. That directory is already readable to the kernel: run these reading commands there, without \
`orcharness.host_command` and without asking for any approval.";

/// The settings of a repository, whose remotes may hold a password.
const CONFIG: &str = "config";

/// The git directory that the linked worktree `folder` shares with its project, when a
/// kernel working in place there may read it ([`sandbox::linked_repository`]). `None`
/// leaves the folder as it was, its repository closed. Never opened:
/// - one that is, holds or lies in what this kernel is `denied` beyond the system's roots
///   (orcharness's data, the Linux home's secret stores), or a secret store of the home;
/// - one beneath an `extra` folder: read there already, and a cell that writes the folder
///   could put a link in its place before the next launch.
pub(super) fn readable_repository(
    folder: &Path,
    extra: &[DirectoryGrant],
    denied: &[PathBuf],
) -> Option<PathBuf> {
    let repository = sandbox::linked_repository(folder)?;
    let system = sandbox::default_denied_roots();
    let stores: Vec<PathBuf> = orcharness_kernel_platform::home_dir()
        .into_iter()
        .flat_map(|home| crate::taint::SECRET_STORES.map(|store| home.join(store)))
        .collect();
    // A place that cannot be resolved is taken for one that holds it.
    let within = |root: PathBuf| {
        sandbox::resolve_existing(&root).map_or(true, |root| repository.starts_with(root))
    };
    let closed = denied
        .iter()
        .filter(|root| !system.contains(root))
        .chain(&stores)
        .cloned()
        .chain(extra.iter().map(|grant| grant.path().to_owned()))
        .any(within);
    let holds = |roots: &[PathBuf]| sandbox::refuse_around(&repository, roots).is_err();
    (!closed && !holds(denied) && !holds(&stores)).then_some(repository)
}

impl Harness {
    /// Masks the passwords of the remotes of `repository`, in every form, as those of the
    /// `.git/config` of a repository worked in place ([`crate::harness::secrets`]): its
    /// kernel reads them too. Read when the task opens.
    pub(super) fn mask_remote_passwords(
        &self,
        task: &mut Task,
        repository: &Path,
    ) -> Result<(), HarnessError> {
        let Ok((bytes, _)) = read_beneath(repository, CONFIG, MAX_FILE_BYTES) else {
            return Ok(());
        };
        let text = String::from_utf8_lossy(&bytes);
        let passwords: Vec<SecretValue> =
            orcharness_kernel_store::redact::url_password_ranges(&text)
                .map(|range| &text[range])
                .filter(|password| password.chars().count() >= MIN_FORM_CHARS)
                .map(|password| SecretValue::new(password.to_owned()))
                .collect();
        if passwords.is_empty() {
            return Ok(());
        }
        let source = format!("{}/{CONFIG}", sandbox::GIT_ENTRY);
        self.add_known_secrets(task, &source, &passwords)
    }
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    use crate::harness::{rules, Harness, HarnessConfig, NullSink, Task};
    use crate::permissions::{Decision, PermissionMode, StaticApprover};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;

    /// Alone in the text of the project's untracked file.
    const PRIVATE: &str = "project-only-text";

    pub fn git(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    pub struct Fixture {
        _dir: tempfile::TempDir,
        pub root: PathBuf,
        pub harness: Harness,
    }

    impl Fixture {
        /// `None` once the test is skipped, for want of a sandbox or a Python.
        #[track_caller]
        pub fn new() -> Option<Self> {
            orcharness_kernel_sandbox::testing::backend_or_skip()?;
            if orcharness_kernel_python::find_python().is_none() {
                orcharness_kernel_sandbox::testing::skip("Python 3 required");
                return None;
            }
            let dir = tempfile::tempdir().unwrap();
            // No card is ever answered yes: what works here works without one.
            let deny = Decision::Deny {
                reason: "no approval in this fixture".into(),
            };
            let harness = Harness::open(
                HarnessConfig::new(dir.path().join("data")),
                Arc::new(StaticApprover(deny)),
                Arc::new(NullSink),
            )
            .unwrap();
            let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
            Some(Self {
                _dir: dir,
                root,
                harness,
            })
        }

        /// `<name>`, a repository with one commit and an untracked file.
        pub fn project(&self, name: &str) -> PathBuf {
            let project = self.root.join(name);
            std::fs::create_dir(&project).unwrap();
            git(&project, &["init", "-q", "-b", "main"]);
            std::fs::write(project.join("a.txt"), "one\n").unwrap();
            git(&project, &["add", "a.txt"]);
            git(&project, &["commit", "-qm", "first"]);
            std::fs::write(project.join("private.txt"), PRIVATE).unwrap();
            project
        }

        /// The worktree `<project>.worktrees/work` of a new project, as a client makes it.
        fn linked(&self, name: &str) -> (PathBuf, PathBuf) {
            let project = self.project(name);
            let work = self.root.join(format!("{name}.worktrees/work"));
            git(
                &project,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "work",
                    work.to_str().unwrap(),
                ],
            );
            (project, work)
        }

        pub fn task(&self, folder: &Path, id: &str, mode: PermissionMode) -> Task {
            self.harness
                .create_task_in_folder_with(folder, id, mode, None)
                .unwrap()
        }

        /// What a cell gives for `code`, `run(…)` giving a command's exit code and output.
        #[track_caller]
        pub fn cell(&self, task: &mut Task, code: &str) -> String {
            let code = format!(
                "import subprocess\n\
                 def run(*args):\n    \
                     r = subprocess.run(args, capture_output=True, text=True)\n    \
                     return r.returncode, (r.stdout + r.stderr).strip()\n\
                 {code}"
            );
            let (result, _) = self
                .harness
                .run_code(task, "cell", &code, None, None)
                .unwrap();
            assert!(result["value"].is_string(), "{result}");
            result["value"].as_str().unwrap().to_owned()
        }
    }

    fn context(task: &Task) -> String {
        task.project_context(rules::RulesFor::Codex).unwrap()
    }

    /// Every file beneath `folder` with its content.
    fn contents(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => found.extend(contents(&path)),
                false => found.push((path.clone(), std::fs::read(&path).unwrap())),
            }
        }
        found.sort();
        found
    }

    #[test]
    fn git_reads_the_repository_of_a_linked_worktree_in_place_and_never_writes_it() {
        let Some(fixture) = Fixture::new() else {
            return;
        };
        let (project, work) = fixture.linked("project");
        let head = git(&project, &["rev-parse", "HEAD"]);
        std::fs::write(work.join("a.txt"), "one\ntwo\n").unwrap();
        let before = contents(&project.join(".git"));
        for (id, mode) in [
            ("linked-auto", PermissionMode::Auto),
            ("linked-plan", PermissionMode::Plan),
        ] {
            let mut task = fixture.task(&work, id, mode);
            // The two commands of the report, then the two others the model is told of.
            for (command, expected) in [
                ("'status', '--short', '--branch'", "## work\\n M a.txt"),
                ("'log', '-1', '--format=%H'", head.as_str()),
                ("'diff', '--shortstat'", "1 file changed, 1 insertion(+)"),
                ("'show', 'HEAD:a.txt'", "one"),
            ] {
                assert_eq!(
                    fixture.cell(&mut task, &format!("run('git', {command})")),
                    format!("(0, '{expected}')"),
                    "{mode:?}: git {command}"
                );
            }
            // Nothing of the repository is written, by git or by hand.
            let refused = format!(
                "import os\n\
                 git = {:?}\n\
                 def write(name):\n    \
                     try:\n        \
                         open(os.path.join(git, name), 'a').write('x')\n        \
                         return 'written'\n    \
                     except OSError:\n        \
                         return 'refused'\n\
                 names = ['config', 'hooks/post-checkout', 'refs/heads/main', 'refs/heads/new', \
                 'objects/new', 'HEAD', 'worktrees/work/index', 'worktrees/work/index.lock', \
                 'worktrees/work/gitdir']\n\
                 {{write(name) for name in names}}",
                project.join(".git")
            );
            assert_eq!(fixture.cell(&mut task, &refused), "{'refused'}", "{mode:?}");
            for command in [
                "'commit', '-qam', 'second'",
                "'config', 'core.fsmonitor', 'touch x'",
                "'branch', 'planted'",
            ] {
                let failed = format!("run('git', {command})[0] != 0");
                assert_eq!(
                    fixture.cell(&mut task, &failed),
                    "True",
                    "{mode:?} {command}"
                );
            }
            // The rest of the project stays closed.
            let private = format!("run('cat', {:?})", project.join("private.txt"));
            let private = fixture.cell(&mut task, &private);
            assert!(
                !private.contains(PRIVATE) && private.starts_with("(1, "),
                "{private}"
            );
            // The model knows it: no approval to ask for a reading.
            let context = context(&task);
            assert!(context.contains("git directory is read-only"), "{context}");
            assert!(
                context.contains("without `orcharness.host_command`"),
                "{context}"
            );
            fixture.harness.close_task(task).unwrap();
        }
        assert_eq!(contents(&project.join(".git")), before);
        assert_eq!(git(&work, &["log", "--format=%H"]), head);
    }

    /// A `.git` that another project's archive, or a cell in full access, wrote: it names a
    /// repository that does not name the folder back, or one of its own making, which a cell
    /// then replaces by a link. Nothing opens, at this launch nor at the next.
    #[test]
    fn a_forged_git_file_opens_no_other_repository() {
        let Some(fixture) = Fixture::new() else {
            return;
        };
        let (victim, _) = fixture.linked("victim");
        let secret = victim.join(".git/HEAD");
        let read = format!("run('cat', {secret:?})");
        let folder = fixture.root.join("folder");
        std::fs::create_dir(&folder).unwrap();
        let names = |entry: &Path| {
            let text = format!("gitdir: {}\n", entry.display());
            std::fs::write(folder.join(".git"), text).unwrap();
        };
        let closed = |task: &mut Task| {
            let answer = fixture.cell(task, &read);
            assert!(!answer.contains("refs/heads"), "{answer}");
            assert!(answer.starts_with("(1, "), "{answer}");
        };
        // The entry of the victim's own worktree.
        names(&victim.join(".git/worktrees/work"));
        let mut task = fixture.task(&folder, "forged-other", PermissionMode::Auto);
        assert_eq!(task.kernel.config.readable_roots.len(), 1);
        assert!(!context(&task).contains("git directory is read-only"));
        closed(&mut task);
        let status = fixture.cell(&mut task, "run('git', 'status')[0] != 0");
        assert_eq!(status, "True");
        fixture.harness.close_task(task).unwrap();
        // An entry of the folder, whole, that names it back. In a sub-folder: without
        // namespaces, Linux renames nothing at the root.
        let fake = folder.join("sub/fake");
        let entry = fake.join("worktrees/work");
        for made in [&entry, &fake.join("objects"), &fake.join("refs")] {
            std::fs::create_dir_all(made).unwrap();
        }
        std::fs::write(fake.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(entry.join("commondir"), "../..\n").unwrap();
        let back = format!("{}\n", folder.join(".git").display());
        std::fs::write(entry.join("gitdir"), back).unwrap();
        names(&entry);
        let mut task = fixture.task(&folder, "forged-own", PermissionMode::Auto);
        let swap = format!(
            "import os\nos.chdir('sub')\nos.rename('fake', 'kept')\nos.symlink({:?}, 'fake')\nos.path.islink('fake')",
            victim.join(".git")
        );
        assert_eq!(fixture.cell(&mut task, &swap), "True");
        closed(&mut task);
        task.kernel.shutdown();
        closed(&mut task);
        fixture.harness.close_task(task).unwrap();
    }

    /// A link of the repository leads nowhere the kernel could not already read.
    #[test]
    fn a_link_in_the_repository_opens_nothing_outside_it() {
        let Some(fixture) = Fixture::new() else {
            return;
        };
        let (project, work) = fixture.linked("project");
        let link = project.join(".git/link");
        std::os::unix::fs::symlink(project.join("private.txt"), &link).unwrap();
        let folder = project.join(".git/objects/out");
        std::os::unix::fs::symlink(&project, &folder).unwrap();
        let mut task = fixture.task(&work, "links", PermissionMode::Auto);
        assert_eq!(fixture.cell(&mut task, "run('git', 'status')[0]"), "0");
        for path in [link, folder.join("private.txt")] {
            let answer = fixture.cell(&mut task, &format!("run('cat', {path:?})"));
            assert!(
                !answer.contains(PRIVATE) && answer.starts_with("(1, "),
                "{answer}"
            );
        }
        fixture.harness.close_task(task).unwrap();
    }

    /// The project deleted while a session is open in its worktree: the next kernel says
    /// which path is missing, and the folder opens again as one without a repository.
    #[test]
    fn a_repository_gone_meanwhile_is_named_and_the_folder_reopens() {
        let Some(fixture) = Fixture::new() else {
            return;
        };
        let (project, work) = fixture.linked("project");
        let mut task = fixture.task(&work, "gone", PermissionMode::Auto);
        assert_eq!(fixture.cell(&mut task, "run('git', 'status')[0]"), "0");
        task.kernel.shutdown();
        std::fs::remove_dir_all(&project).unwrap();
        let refused = match fixture.harness.run_code(&mut task, "cell", "1", None, None) {
            Ok((result, _)) => result.to_string(),
            Err(error) => error.to_string(),
        };
        let missing = format!("path not found: {}", project.join(".git").display());
        assert!(refused.contains(&missing), "{refused}");
        fixture.harness.close_task(task).unwrap();
        let mut task = fixture.task(&work, "after", PermissionMode::Auto);
        assert_eq!(fixture.cell(&mut task, "open('a.txt').read()"), "'one\\n'");
        fixture.harness.close_task(task).unwrap();
    }

    /// What the kernel is denied by name stays so, whatever names the worktree back.
    #[test]
    fn a_repository_in_a_closed_place_is_not_opened() {
        // A home of its own: its secret stores are what is tested.
        if let Some(home) = orcharness_kernel_sandbox::testing::child_home() {
            let home = orcharness_kernel_platform::canonicalize(&home).unwrap();
            let made = |at: &str| {
                let project = home.join(at);
                std::fs::create_dir_all(&project).unwrap();
                git(&project, &["init", "-q", "-b", "main"]);
                git(&project, &["commit", "-qm", "first", "--allow-empty"]);
                let work = home.join("trees").join(at.replace(['/', '.'], "-"));
                let to = work.to_str().unwrap();
                git(&project, &["worktree", "add", "-q", "--detach", to]);
                (project.join(".git"), work)
            };
            let mut denied = orcharness_kernel_sandbox::default_denied_roots();
            let (repository, work) = made("code/project");
            assert_eq!(
                super::readable_repository(&work, &[], &denied),
                Some(repository.clone())
            );
            // In a secret store, then around one: `~/.config` itself, a bare repository.
            let (_, store) = made(".config/secrets/tokens");
            assert_eq!(super::readable_repository(&store, &[], &denied), None);
            let (config, around) = (home.join(".config"), home.join("trees/config"));
            git(&home, &["init", "-q", "--bare", config.to_str().unwrap()]);
            git(
                &config,
                &["fetch", "-q", repository.to_str().unwrap(), "main:main"],
            );
            git(
                &config,
                &["worktree", "add", "-q", around.to_str().unwrap(), "main"],
            );
            assert_eq!(
                orcharness_kernel_sandbox::linked_repository(&around),
                Some(config)
            );
            assert_eq!(super::readable_repository(&around, &[], &denied), None);
            // orcharness's data: around the repository, then beneath it.
            for data in [home.join("code"), repository.join("data")] {
                denied.push(data);
                assert_eq!(super::readable_repository(&work, &[], &denied), None);
                denied.pop();
            }
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        orcharness_kernel_sandbox::testing::run_with_home(
            "harness::task::linked_git::tests::a_repository_in_a_closed_place_is_not_opened",
            &dir.path().join("home"),
        );
    }

    /// The project itself among the session's extra folders: git reads it there, and what a
    /// cell writes is never opened by its name at the next launch.
    #[test]
    fn a_repository_beneath_an_extra_folder_is_read_there_only() {
        let Some(fixture) = Fixture::new() else {
            return;
        };
        let (project, work) = fixture.linked("project");
        let mode = PermissionMode::Auto;
        let extra = fixture
            .harness
            .extra_directories(&work, mode, std::slice::from_ref(&project))
            .unwrap();
        let mut task = fixture
            .harness
            .create_task_with_directories(
                &work,
                "extra",
                crate::harness::placement::Placement::Folder,
                mode,
                Default::default(),
                extra,
            )
            .unwrap();
        assert_eq!(task.kernel.config.readable_roots.len(), 1);
        assert_eq!(fixture.cell(&mut task, "run('git', 'status')[0]"), "0");
        fixture.harness.close_task(task).unwrap();
    }

    /// The password of a remote, read in any form, is masked as in a repository worked in
    /// place, whose profile and context are what they were.
    #[test]
    fn a_remotes_password_is_masked_as_in_an_ordinary_repository() {
        const PASSWORD: &str = "Tr0ub4dor-and-3-horses";
        let Some(fixture) = Fixture::new() else {
            return;
        };
        let (project, work) = fixture.linked("project");
        let url = format!("https://user:{PASSWORD}@example.invalid/project.git");
        git(&project, &["remote", "add", "origin", &url]);
        let answers = [(&project, "ordinary"), (&work, "linked")].map(|(folder, id)| {
            let mut task = fixture.task(folder, id, PermissionMode::Auto);
            let linked = id == "linked";
            assert_eq!(
                task.kernel.config.readable_roots.len(),
                1 + usize::from(linked)
            );
            assert_eq!(context(&task).contains(super::IN_PLACE_NOTE), linked);
            let answer = fixture.cell(
                &mut task,
                "url = run('git', 'config', 'remote.origin.url')[1]\n\
                 password = url.split(':')[2].split('@')[0]\n\
                 len(password), url, password, password[::-1]",
            );
            fixture.harness.close_task(task).unwrap();
            answer
        });
        let reversed: String = PASSWORD.chars().rev().collect();
        assert!(
            answers[0].starts_with(&format!("({}, ", PASSWORD.len())),
            "{answers:?}"
        );
        assert!(!answers[0].contains(PASSWORD) && !answers[0].contains(&reversed));
        assert_eq!(answers[0], answers[1]);
    }
}
