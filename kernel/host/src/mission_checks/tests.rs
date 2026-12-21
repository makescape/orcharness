use super::*;
use orcharness_kernel_core::harness::MissionEvidenceBinding;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

#[path = "native_mission.rs"]
mod native_mission;

struct Fixture {
    repo: tempfile::TempDir,
    scratch: tempfile::TempDir,
    checkpoint: String,
}

impl Fixture {
    fn new(format: &str) -> Self {
        let repo = tempfile::tempdir().unwrap();
        let scratch = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let root = repo.path();
        git(
            root,
            &[
                "init",
                "-q",
                "--template=",
                &format!("--object-format={format}"),
            ],
        );
        fs::create_dir(root.join("src")).unwrap();
        fs::create_dir_all(root.join(".git/info")).unwrap();
        fs::write(
            root.join(".git/info/attributes"),
            "src/exported.txt -text\n",
        )
        .unwrap();
        fs::write(
            root.join("src/.gitattributes"),
            "exported.txt export-ignore export-subst text eol=crlf\n",
        )
        .unwrap();
        fs::write(root.join("src/exported.txt"), b"frozen $Format:%H$\n").unwrap();
        git(root, &["add", "--all"]);
        git(
            root,
            &[
                "-c",
                "user.name=agent-local",
                "-c",
                "user.email=agent-local@invalid",
                "commit",
                "-qm",
                "synthetic checkpoint",
            ],
        );
        let checkpoint = git(root, &["rev-parse", "HEAD"]);
        fs::write(root.join("src/exported.txt"), "mutable checkout\n").unwrap();
        fs::write(
            root.join("untracked-sentinel"),
            "synthetic confidential marker\n",
        )
        .unwrap();
        Self {
            repo,
            scratch,
            checkpoint,
        }
    }

    fn request(&self, id: u64, definition: MissionCheckDefinition) -> MissionCheckRequest {
        MissionCheckRequest {
            binding: MissionEvidenceBinding {
                operation_id: format!("{id:064x}"),
                revision: "approved-revision".into(),
                checkpoint: self.checkpoint.clone(),
                policy_digest: "d".repeat(64),
            },
            definitions: BTreeMap::from([("approved-check".into(), definition)]),
        }
    }

    fn run(
        &self,
        request: &MissionCheckRequest,
        cgroup: &Path,
    ) -> Result<Vec<MissionCheck>, String> {
        let result = run_checks(
            request,
            &self.repo.path().join(".git"),
            self.scratch.path(),
            cgroup,
        );
        assert!(
            fs::read_dir(self.scratch.path()).unwrap().all(|entry| entry
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "json")),
            "disposable check snapshot was retained"
        );
        result
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let result = Command::new("/usr/bin/git")
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "fixture git {args:?}: {result:?}");
    String::from_utf8(result.stdout).unwrap().trim().into()
}

fn shell(script: &str) -> MissionCheckDefinition {
    MissionCheckDefinition {
        argv: vec!["/bin/sh".into(), "-ec".into(), script.into()],
        timeout_seconds: 10,
        memory_bytes: 64 * 1024 * 1024,
        max_processes: 24,
        output_bytes: 1024,
    }
}

#[test]
fn malformed_binding_is_refused_before_scratch_or_dispatch() {
    let fixture = Fixture::new("sha1");
    let mut request = fixture.request(1, shell("true"));
    request.binding.checkpoint = "HEAD".into();
    assert!(fixture
        .run(&request, fixture.scratch.path())
        .unwrap_err()
        .contains("invalid approved"));
    assert_eq!(fs::read_dir(fixture.scratch.path()).unwrap().count(), 0);
}

#[test]
fn unavailable_domain_and_incomplete_intent_never_produce_a_receipt() {
    let fixture = Fixture::new("sha1");
    let request = fixture.request(1, shell("true"));
    assert!(fixture.run(&request, fixture.scratch.path()).is_err());
    let retry = fixture.run(&request, fixture.scratch.path()).unwrap_err();
    assert!(
        retry.contains("operation has no completed receipt"),
        "{retry}"
    );
}

#[test]
#[ignore = "requires a delegated Linux cgroup and unprivileged bubblewrap"]
fn native_pinned_immutable_offline_tree_and_receipt_reuse() {
    let scope = delegated_fixture();
    for (index, format) in ["sha1", "sha256"].into_iter().enumerate() {
        let fixture = Fixture::new(format);
        let synthetic_secret = fixture.repo.path().join("untracked-sentinel");
        let definition = shell(&format!(
            r#"
test "$HOME" = /scratch/home
test "$TMPDIR" = /scratch/tmp
test ! -e /metadata
test ! -e /objects
test ! -e .git
test ! -e '{}'
test ! -e '{}'
printf 'frozen $Format:%%H$\n' > "$TMPDIR/expected"
cmp "$TMPDIR/expected" src/exported.txt
if (printf x > src/exported.txt) 2>/dev/null; then exit 1; fi
/usr/bin/python3 -c 'import errno, socket
try:
    socket.socket()
except OSError as error:
    assert error.errno == errno.EPERM
else:
    raise SystemExit(1)'
"#,
            synthetic_secret.display(),
            fixture.scratch.path().display(),
        ));
        let mut request = fixture.request(index as u64 + 1, definition);
        let first = fixture.run(&request, &scope.path).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].binding, request.binding);
        assert!(first[0].passed);
        assert!(first[0].stop_receipt.starts_with("sealed:mission-"));
        let retry = fixture.run(&request, fixture.scratch.path()).unwrap();
        assert_eq!(retry[0].stop_receipt, first[0].stop_receipt);
        request.definitions.get_mut("approved-check").unwrap().argv[2] = "exit 49".into();
        assert!(fixture
            .run(&request, &scope.path)
            .unwrap_err()
            .contains("inputs changed"));
        assert_eq!(
            fs::read_to_string(fixture.repo.path().join("src/exported.txt")).unwrap(),
            "mutable checkout\n"
        );
        scope.assert_empty();
    }
}

#[test]
#[ignore = "requires a delegated Linux cgroup and unprivileged bubblewrap"]
fn native_limits_and_failures_leave_no_live_domain() {
    let scope = delegated_fixture();
    let fixture = Fixture::new("sha1");

    let red = fixture.request(1, shell("exit 7"));
    let failed = fixture.run(&red, &scope.path).unwrap();
    assert!(!failed[0].passed);
    assert!(failed[0].stop_receipt.starts_with("sealed:mission-"));
    scope.assert_empty();

    let mut exact_output = shell("printf 01234567; printf 01234567 >&2");
    exact_output.output_bytes = 16;
    let exact = fixture.request(2, exact_output.clone());
    assert!(fixture.run(&exact, &scope.path).unwrap()[0].passed);
    exact_output.output_bytes = 15;
    let overflow = fixture.request(3, exact_output);
    assert!(fixture
        .run(&overflow, &scope.path)
        .unwrap_err()
        .contains("combined output limit"));
    scope.assert_empty();

    let mut delayed = shell("setsid /usr/bin/sleep 20 & wait");
    delayed.timeout_seconds = 1;
    let timeout = fixture.request(4, delayed);
    let started = Instant::now();
    assert!(fixture
        .run(&timeout, &scope.path)
        .unwrap_err()
        .contains("timed out"));
    assert!(started.elapsed() < Duration::from_secs(5));
    scope.assert_empty();

    let bwrap = containment::trusted_bwrap().unwrap();
    let definition = shell("true");
    let started = Instant::now();
    let (mut command, filter) =
        containment::offline_command(bwrap, &definition, started + Duration::from_secs(1)).unwrap();
    let (reader, writer) = io::pipe().unwrap();
    command
        .args([
            "--remount-ro",
            "/",
            "--",
            "/bin/sh",
            "-ec",
            "printf .; setsid /usr/bin/sleep 20 & wait",
        ])
        .stdout(writer);
    let mut output = containment::Output::new(reader, definition.output_bytes).unwrap();
    let (status, receipt) = containment::run_scoped(
        command,
        &filter,
        &scope.path,
        &definition,
        started + Duration::from_secs(8),
        None,
        Some(&mut output),
    )
    .unwrap();
    assert_eq!(output.first(), Some(STARTED));
    assert!(!status.success());
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(receipt.starts_with("sealed:mission-"));
    scope.assert_empty();

    let memory = fixture.request(
        5,
        shell("/usr/bin/python3 -c 'bytearray(96 * 1024 * 1024)'"),
    );
    assert!(fixture
        .run(&memory, &scope.path)
        .unwrap_err()
        .contains("memory limit"));
    scope.assert_empty();

    let mut processes = shell(
        r#"/usr/bin/python3 -c 'import errno, subprocess
children = []
try:
    for n in range(12):
        children.append(subprocess.Popen(["/usr/bin/sleep", "0.5"]))
except OSError as error:
    assert error.errno == errno.EAGAIN
else:
    raise SystemExit(1)
finally:
    for child in children:
        child.wait()'"#,
    );
    processes.max_processes = 8;
    let processes = fixture.request(6, processes);
    assert!(fixture.run(&processes, &scope.path).unwrap()[0].passed);
    scope.assert_empty();
}

struct DelegatedFixture {
    path: PathBuf,
}

impl DelegatedFixture {
    fn assert_empty(&self) {
        assert!(fs::read_dir(&self.path)
            .unwrap()
            .all(|entry| { !entry.unwrap().file_type().unwrap().is_dir() }));
    }
}

impl Drop for DelegatedFixture {
    fn drop(&mut self) {
        fs::remove_dir(&self.path).unwrap();
    }
}

fn delegated_fixture() -> DelegatedFixture {
    let root = PathBuf::from(
        std::env::var_os("ORCHARNESS_TEST_MISSION_CGROUP").expect("delegated test cgroup"),
    );
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random).unwrap();
    let path = root.join(format!("checks-fixture-{:x}", u64::from_ne_bytes(random)));
    fs::create_dir(&path).unwrap();
    fs::write(path.join("cgroup.subtree_control"), "+memory +pids").unwrap();
    DelegatedFixture { path }
}
