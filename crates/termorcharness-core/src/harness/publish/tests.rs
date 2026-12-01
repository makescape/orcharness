//! Real repositories, a local bare repository as `origin`, and a fake `gh`:
//! nothing reaches the network.
use super::*;
use crate::flags::Flags;
use crate::harness::{HarnessConfig, NullSink};
use crate::permissions::{Decision, StaticApprover};
use std::process::Command;
use std::sync::Arc;
use termorcharness_git::Worktree;

const TASK: &str = "desk-42";

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // `status` must not refresh the index the tests compare byte for byte.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn git_fails(dir: &Path, args: &[&str]) -> bool {
    !Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap()
        .status
        .success()
}

struct Fixture {
    dir: tempfile::TempDir,
    repo: PathBuf,
    bare: PathBuf,
    harness: Harness,
    worktree: Worktree,
}

impl Fixture {
    /// A project with one commit, `origin` a local bare repository holding it,
    /// and a worktree task journaled as the harness does.
    fn new(flag: bool) -> Self {
        Self::with_base(flag, &[])
    }

    /// As [`Self::new`], the base also holding `files`.
    fn with_base(flag: bool, files: &[(&str, &[u8])]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("project");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        // The developer's own configuration must not sign or rename anything here.
        for (key, value) in [
            ("user.name", "Kevin Test"),
            ("user.email", "kevin@example.com"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
            ("push.gpgsign", "false"),
        ] {
            git(&repo, &["config", key, value]);
        }
        std::fs::write(repo.join("README.md"), "bonjour\n").unwrap();
        std::fs::write(repo.join("data.csv"), "a,b\n1,2\n").unwrap();
        for (path, bytes) in files {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        git(&repo, &["add", "-f", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let bare = dir.path().join("origin.git");
        git(
            dir.path(),
            &["init", "-q", "--bare", bare.to_str().unwrap()],
        );
        git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git(&repo, &["push", "-q", "origin", "main"]);

        let worktree = Worktree::create(&repo, &dir.path().join("wt"), TASK, "HEAD").unwrap();
        let data = dir.path().join("data");
        let mut config = HarnessConfig::new(&data);
        let env = flag.then_some("changes.publish=on");
        config.flags = Flags::load(&data, env, &[]).unwrap();
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let fixture = Self {
            dir,
            repo,
            bare,
            harness,
            worktree,
        };
        fixture.created(false);
        fixture
    }

    fn created(&self, in_place: bool) {
        let w = &self.worktree;
        self.harness
            .record(
                TASK,
                None,
                "task.created",
                json!({ "repo": w.repo, "base": w.base, "worktree": w.path,
                        "checkpointRef": w.checkpoint_ref, "inPlace": in_place }),
            )
            .unwrap();
    }

    /// A turn that wrote `path`, closed by its checkpoint.
    fn change(&self, path: &str, text: &str) -> String {
        std::fs::write(self.worktree.path.join(path), text).unwrap();
        let scratch = self.dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        self.worktree.checkpoint("tour", &scratch).unwrap().commit
    }

    fn tools(&self) -> PublishTools {
        PublishTools {
            gh: GhProgram::Absent,
            timeout: Duration::from_secs(30),
        }
    }

    fn publish(&self, request: &PublishRequest) -> Result<Published, HarnessError> {
        self.harness
            .publish_changes_with(TASK, request, &self.tools())
    }

    fn kinds(&self) -> Vec<String> {
        self.events().into_iter().map(|(k, _)| k).collect()
    }

    fn events(&self) -> Vec<(String, serde_json::Value)> {
        self.harness
            .journal()
            .task_events(TASK)
            .unwrap()
            .into_iter()
            .map(|e| (e.kind, e.payload))
            .collect()
    }

    fn refused(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter(|(k, _)| k == "task.publish_refused")
            .map(|(_, p)| p["reason"].as_str().unwrap().to_owned())
            .collect()
    }

    /// What the user has: HEAD, current branch, index, status, branches, and the files' bytes.
    fn user_state(&self) -> Vec<String> {
        vec![
            git(&self.repo, &["rev-parse", "HEAD"]),
            git(&self.repo, &["symbolic-ref", "HEAD"]),
            git(&self.repo, &["ls-files", "--stage"]),
            git(
                &self.repo,
                &["status", "--porcelain", "--untracked-files=all"],
            ),
            git(
                &self.repo,
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    "refs/heads",
                    "refs/tags",
                ],
            ),
            std::fs::read_to_string(self.repo.join("README.md")).unwrap(),
            std::fs::read_to_string(self.repo.join("data.csv")).unwrap(),
            format!("{:?}", std::fs::read(self.repo.join(".git/index")).unwrap()),
        ]
    }
}

fn reason(result: Result<Published, HarnessError>) -> String {
    match result {
        Err(HarnessError::Publish(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[cfg(feature = "orchestration")]
#[test]
fn automatic_plan_publication_requires_accepted_steps_and_the_verified_tree() {
    let f = Fixture::new(true);
    let checkpoint = f.change("data.csv", "new data\n");
    let declaration = f
        .harness
        .record(
            TASK,
            None,
            "plan.declared",
            json!({
                "plan":"p1", "automatic":{"base":f.worktree.base,"mode":"auto","authority":"fixture","routes":{}},
                "nodes":[{"id":"a","title":"a","prompt":"do a"}]
            }),
        )
        .unwrap()
        .seq;
    assert!(reason(f.publish(&PublishRequest::default())).contains("checkpoint accepté"));
    assert!(git_fails(
        &f.bare,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));

    let intent = f
        .harness
        .record(
            TASK,
            None,
            "plan.attempt_intent",
            json!({
                "plan":"p1", "node":"a", "attempt":1
            }),
        )
        .unwrap()
        .seq;
    f.harness
        .record(
            TASK,
            None,
            "worker.spawned",
            json!({
                "plan":"p1", "node":"a", "task":"worker", "attempt":1, "intentSeq":intent
            }),
        )
        .unwrap();
    f.harness.record(TASK, None, "plan.node", json!({
        "plan":"p1", "node":"a", "task":"worker", "state":"done",
        "accepted":{"attempt":1,"intentSeq":intent,"turn":1,"base":f.worktree.base,"commit":checkpoint}
    })).unwrap();
    assert!(reason(f.publish(&PublishRequest::default())).contains("arbre exact"));
    assert!(git_fails(
        &f.bare,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));

    let tree = git(&f.repo, &["rev-parse", &format!("{checkpoint}^{{tree}}")]);
    f.harness
        .record(
            TASK,
            Some(1),
            "verification.finished",
            json!({
                "status":"verified", "treeUnchanged":true, "tree":tree
            }),
        )
        .unwrap();
    // The right bytes and a verified tree do not alone establish that the
    // accepted worker checkpoint was assembled.
    assert!(reason(f.publish(&PublishRequest::default())).contains("filiation"));
    assert!(git_fails(
        &f.bare,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
    let assembly = json!({
        "plan":"p1", "declarationSeq":declaration, "base":f.worktree.base,
        "commit":checkpoint, "tree":tree,
        "inputs":[{"node":"a","task":"worker","intentSeq":intent,"base":f.worktree.base,"commit":checkpoint}],
        "merged":[], "taintedWorkers":[]
    });
    let proposal = json!({"assembly":assembly,"before":f.worktree.base,"candidate":checkpoint,"paths":["data.csv"]});
    f.harness
        .record(TASK, None, "plan.assembly_prepared", assembly)
        .unwrap();
    f.harness
        .record(TASK, None, "plan.assembly_proposed", proposal.clone())
        .unwrap();
    let assembly_intent = f
        .harness
        .record(
            TASK,
            None,
            "plan.assembly_intent",
            json!({"proposal":proposal,"expectedRef":""}),
        )
        .unwrap()
        .seq;
    f.harness
        .record(
            TASK,
            None,
            "checkpoint.created",
            json!({"commit":checkpoint}),
        )
        .unwrap();
    f.harness
        .record(
            TASK,
            None,
            "plan.assembly_materialized",
            json!({"intentSeq":assembly_intent,"proposal":proposal,"checkpoint":checkpoint}),
        )
        .unwrap();
    f.harness
        .record(TASK, Some(2), "turn.started", json!({}))
        .unwrap();
    f.harness
        .record(
            TASK,
            Some(2),
            "verification.finished",
            json!({"status":"verified","treeUnchanged":true,"tree":tree}),
        )
        .unwrap();
    f.harness
        .record(
            TASK,
            Some(2),
            "checkpoint.created",
            json!({"commit":checkpoint}),
        )
        .unwrap();
    f.harness
        .record(
            TASK,
            Some(2),
            "turn.finished",
            json!({"checkpoint":checkpoint,"completion":"verified"}),
        )
        .unwrap();
    assert_eq!(
        f.publish(&PublishRequest::default()).unwrap().checkpoint,
        checkpoint
    );
}

#[cfg(not(feature = "orchestration"))]
#[test]
fn automatic_plan_publication_is_held_without_orchestration() {
    let f = Fixture::new(true);
    f.change("data.csv", "new data\n");
    f.harness
        .record(
            TASK,
            None,
            "plan.declared",
            json!({
                "plan":"p1", "automatic":{}, "nodes":[{"id":"a","title":"a","prompt":"do a"}]
            }),
        )
        .unwrap();
    assert!(reason(f.publish(&PublishRequest::default())).contains("orchestration"));
    assert!(git_fails(
        &f.bare,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
}

#[cfg(feature = "orchestration")]
#[test]
fn unaccepted_automatic_worker_cannot_publish() {
    let f = Fixture::new(true);
    f.change("data.csv", "new data\n");
    f.harness
        .record(
            "worker",
            None,
            "task.created",
            json!({
                "repo":f.worktree.repo, "base":f.worktree.base,
                "checkpointRef":f.worktree.checkpoint_ref, "inPlace":false,
                "worker":{"coordinator":TASK,"plan":"p1","node":"a","intentSeq":42}
            }),
        )
        .unwrap();
    let result = f
        .harness
        .publish_changes_with("worker", &PublishRequest::default(), &f.tools());
    assert!(reason(result).contains("accepté"));
    assert!(git_fails(
        &f.bare,
        &["rev-parse", "--verify", "refs/heads/termorcharness/worker"]
    ));
}

#[test]
fn a_checkpoint_containing_attachments_is_refused_before_publication() {
    let f = Fixture::new(true);
    let attachment = f.repo.join(".termorcharness-attachments/batch");
    std::fs::create_dir_all(&attachment).unwrap();
    std::fs::write(attachment.join("private.txt"), "private").unwrap();
    git(&f.repo, &["add", "-f", ".termorcharness-attachments"]);
    git(&f.repo, &["commit", "-q", "-m", "old checkpoint"]);
    let commit = git(&f.repo, &["rev-parse", "HEAD"]);
    git(
        &f.repo,
        &["update-ref", &f.worktree.checkpoint_ref, &commit],
    );

    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("pièces jointes"), "{said}");
    assert!(git_fails(
        &f.repo,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
}

#[test]
fn a_checkpoint_containing_a_unicode_attachment_alias_is_refused_before_publication() {
    let f = Fixture::new(true);
    let name = ".TERMORCHARNESS-ATTACHMENTſ";
    let attachment = f.repo.join(name).join("batch");
    std::fs::create_dir_all(&attachment).unwrap();
    std::fs::write(attachment.join("private.txt"), "private").unwrap();
    git(&f.repo, &["add", "-f", "--", name]);
    git(&f.repo, &["commit", "-q", "-m", "old alias"]);
    let commit = git(&f.repo, &["rev-parse", "HEAD"]);
    git(
        &f.repo,
        &["update-ref", &f.worktree.checkpoint_ref, &commit],
    );
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("pièces jointes"), "{said}");
    assert!(git_fails(
        &f.repo,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
}

#[test]
fn with_the_flag_off_nothing_is_done_or_journaled() {
    let f = Fixture::new(false);
    f.change("new.txt", "x\n");
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("changes.publish"), "{said}");
    assert!(!f.kinds().iter().any(|k| k.starts_with("task.publish")));
    assert!(git_fails(
        &f.repo,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
}

#[test]
fn never_during_a_turn() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    f.harness
        .record(TASK, Some(1), "turn.started", json!({ "consigne": "go" }))
        .unwrap();
    match f.publish(&PublishRequest::default()) {
        Err(HarnessError::TurnRunning(1)) => {}
        other => panic!("{other:?}"),
    }
    // Nothing written into the running turn.
    assert_eq!(f.kinds().last().unwrap(), "turn.started");
    assert!(git_fails(
        &f.repo,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
}

#[test]
fn a_folder_worked_in_place_or_a_session_without_project_is_refused() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    // The last `task.created` would not count: start from a journal that says in place.
    let task = "desk-place";
    f.harness
        .record(
            task,
            None,
            "task.created",
            json!({ "inPlace": true, "repo": f.repo }),
        )
        .unwrap();
    let said = match f
        .harness
        .publish_changes_with(task, &PublishRequest::default(), &f.tools())
    {
        Err(HarnessError::Publish(reason)) => reason,
        other => panic!("{other:?}"),
    };
    assert!(said.contains("sur place"), "{said}");
    let journaled = f.harness.journal().task_events(task).unwrap();
    assert_eq!(journaled.last().unwrap().kind, "task.publish_refused");
}

#[test]
fn an_empty_change_is_refused() {
    let f = Fixture::new(true);
    // No checkpoint yet.
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("aucun changement"), "{said}");
    // A checkpoint whose tree is the base's: a file written then removed.
    f.change("tmp.txt", "x\n");
    std::fs::remove_file(f.worktree.path.join("tmp.txt")).unwrap();
    let scratch = f.dir.path().join("scratch");
    f.worktree.checkpoint("tour 2", &scratch).unwrap();
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("identique au départ"), "{said}");
    assert_eq!(f.refused().len(), 2);
    assert!(git_fails(
        &f.bare,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
}

#[test]
fn an_existing_local_branch_is_never_overwritten() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    git(&f.repo, &["branch", "termorcharness/mine"]);
    let before = git(&f.repo, &["rev-parse", "termorcharness/mine"]);
    let request = PublishRequest {
        branch: Some("mine".into()),
        ..Default::default()
    };
    let said = reason(f.publish(&request));
    assert!(said.contains("existe déjà dans le projet"), "{said}");
    assert_eq!(git(&f.repo, &["rev-parse", "termorcharness/mine"]), before);
    assert!(git_fails(
        &f.bare,
        &["rev-parse", "--verify", "refs/heads/termorcharness/mine"]
    ));
}

#[test]
fn an_existing_remote_branch_is_never_overwritten() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    git(
        &f.repo,
        &[
            "push",
            "-q",
            "origin",
            "main:refs/heads/termorcharness/desk-42",
        ],
    );
    let before = git(&f.bare, &["rev-parse", "refs/heads/termorcharness/desk-42"]);
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("existe déjà sur origin"), "{said}");
    assert_eq!(
        git(&f.bare, &["rev-parse", "refs/heads/termorcharness/desk-42"]),
        before
    );
    assert!(git_fails(
        &f.repo,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
}

#[test]
fn an_invalid_branch_name_is_refused_before_any_git() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    for bad in ["../main", "-f", "a b", "x.lock", "a/b"] {
        let request = PublishRequest {
            branch: Some(bad.into()),
            ..Default::default()
        };
        let said = reason(f.publish(&request));
        assert!(said.contains("nom de branche refusé"), "{bad}: {said}");
    }
}

#[cfg(unix)]
#[test]
fn a_push_the_remote_refuses_leaves_no_local_branch() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    let hook = f.bare.join("hooks/pre-receive");
    std::fs::write(
        &hook,
        "#!/bin/sh\necho 'policy: no termorcharness branches' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let before = f.user_state();
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("git push refusé"), "{said}");
    assert!(
        said.contains("policy: no termorcharness branches"),
        "{said}"
    );
    assert!(said.contains("a été retirée"), "{said}");
    assert!(git_fails(
        &f.repo,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
    assert_eq!(f.user_state(), before);
    // A retry once the remote accepts publishes cleanly.
    std::fs::remove_file(&hook).unwrap();
    let published = f.publish(&PublishRequest::default()).unwrap();
    assert_eq!(published.branch, "termorcharness/desk-42");
}

#[test]
fn a_project_without_origin_is_refused() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    git(&f.repo, &["remote", "remove", "origin"]);
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("origin"), "{said}");
    assert!(git_fails(
        &f.repo,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
}

#[test]
fn one_commit_on_the_base_with_the_checkpoint_tree_and_the_project_untouched() {
    let f = Fixture::new(true);
    let first = f.change("new.txt", "x\n");
    let checkpoint = f.change("data.csv", "a,b\n3,4\n");
    // The user's own uncommitted work, staged and not.
    std::fs::write(f.repo.join("README.md"), "mine\n").unwrap();
    std::fs::write(f.repo.join("draft.txt"), "draft\n").unwrap();
    git(&f.repo, &["add", "draft.txt"]);
    let before = f.user_state();
    let request = PublishRequest {
        branch: Some("fix-data".into()),
        message: Some("Corrige les données\n\nDétail.".into()),
        title: None,
        allow_tainted: false,
    };
    let published = f.publish(&request).unwrap();

    let after = f.user_state();
    let new_branch = format!("refs/heads/termorcharness/fix-data {}", published.commit);
    let mut expected = before.clone();
    // Only one new ref among the branches.
    let mut refs: Vec<&str> = expected[4].lines().collect();
    refs.push(&new_branch);
    refs.sort();
    expected[4] = refs.join("\n");
    assert_eq!(after, expected);

    let base = &f.worktree.base;
    assert_eq!(published.base, *base);
    assert_eq!(published.checkpoint, checkpoint);
    assert_eq!(
        git(
            &f.repo,
            &["rev-list", "--parents", "-n", "1", &published.commit]
        ),
        format!("{} {base}", published.commit),
        "exactly one parent, the base"
    );
    assert_eq!(
        git(
            &f.repo,
            &["rev-parse", &format!("{}^{{tree}}", published.commit)]
        ),
        git(&f.repo, &["rev-parse", &format!("{checkpoint}^{{tree}}")])
    );
    assert_eq!(
        git(
            &f.repo,
            &["log", "-1", "--format=%an <%ae>|%cn|%B", &published.commit]
        ),
        "Kevin Test <kevin@example.com>|Kevin Test|Corrige les données\n\nDétail."
    );
    let mut files = published.files.clone();
    files.sort();
    assert_eq!(files, ["data.csv", "new.txt"]);
    // On origin: the commit, and none of the checkpoint commits.
    assert_eq!(
        git(
            &f.bare,
            &["rev-parse", "refs/heads/termorcharness/fix-data"]
        ),
        published.commit
    );
    for private in [&first, &checkpoint] {
        assert!(
            git_fails(&f.bare, &["cat-file", "-e", private]),
            "{private} was pushed"
        );
    }
    assert!(git(
        &f.bare,
        &["for-each-ref", "refs/termorcharness", "refs/tags"]
    )
    .is_empty());
    // A local remote is no platform: no address, which is not an error.
    assert_eq!(published.pull_request, None);
    assert!(!published.tainted);
    let events = f.events();
    let (kind, payload) = events.last().unwrap();
    assert_eq!(kind, "task.changes_published");
    assert_eq!(payload["branch"], "termorcharness/fix-data");
    assert_eq!(payload["commit"], published.commit.as_str());
    assert_eq!(payload["tainted"], false);
    assert!(payload["pullRequest"].is_null());
    // Published once: the same name again is a refusal, never an overwrite.
    let said = reason(f.publish(&request));
    assert!(said.contains("existe déjà"), "{said}");
}

#[test]
fn a_tainted_task_is_refused_unless_the_human_lifts_it_and_the_journal_keeps_that() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    f.harness
        .record(
            TASK,
            None,
            "task.tainted",
            json!({ "source": { "kind": "file" } }),
        )
        .unwrap();
    let request = PublishRequest {
        title: Some("Ajoute la page de connexion".into()),
        ..Default::default()
    };
    let before = f.user_state();
    let said = reason(f.publish(&request));
    assert!(
        said.contains("contaminée") && said.contains("--allow-tainted"),
        "{said}"
    );
    // Refused before any commit, branch or push.
    assert_eq!(f.user_state(), before);
    assert!(git_fails(
        &f.bare,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
    let (kind, payload) = f.events().pop().unwrap();
    assert_eq!(kind, "task.publish_refused");
    assert_eq!(payload["tainted"], true);
    assert!(payload.get("allowedTainted").is_none());

    let allowed = PublishRequest {
        allow_tainted: true,
        ..request
    };
    let published = f.publish(&allowed).unwrap();
    assert!(published.tainted && published.allowed_tainted);
    assert_eq!(
        git(&f.repo, &["log", "-1", "--format=%B", &published.commit]),
        "Ajoute la page de connexion"
    );
    let (kind, payload) = f.events().pop().unwrap();
    assert_eq!(kind, "task.changes_published");
    assert_eq!(payload["tainted"], true);
    assert_eq!(payload["allowedTainted"], true);
}

#[test]
fn an_untainted_publication_journals_no_override() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    // Asking for the override on a clean task changes nothing and records none.
    let published = f
        .publish(&PublishRequest {
            allow_tainted: true,
            ..Default::default()
        })
        .unwrap();
    assert!(!published.tainted && !published.allowed_tainted);
    let (_, payload) = f.events().pop().unwrap();
    assert_eq!(payload["allowedTainted"], false);
}

#[test]
fn the_default_message_comes_from_the_title() {
    assert_eq!(
        message_for("t", &PublishRequest::default()).unwrap(),
        "Changements de la tâche termorcharness t"
    );
    let long = PublishRequest {
        title: Some("x".repeat(100)),
        ..Default::default()
    };
    assert_eq!(
        message_for("t", &long).unwrap().chars().count(),
        TITLE_LIMIT
    );
    let blank = PublishRequest {
        message: Some("  \n ".into()),
        ..Default::default()
    };
    assert!(message_for("t", &blank).is_err());
}

#[test]
fn a_credential_in_the_remote_url_never_reaches_the_journal_or_the_error() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    // Nothing listens on port 9 of this machine: refused at once, no network.
    git(
        &f.repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://kevin:s3cret-token@127.0.0.1:9/o/r.git",
        ],
    );
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(!said.contains("s3cret-token"), "{said}");
    let journal = serde_json::to_string(&f.events()).unwrap();
    assert!(!journal.contains("s3cret-token"), "{journal}");
    assert!(git_fails(
        &f.repo,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));

    // Published through an `insteadOf` to the local remote: the journal keeps the URL without userinfo.
    let secret_url = "https://kevin:s3cret-token@github.com/o/r.git";
    git(&f.repo, &["remote", "set-url", "origin", secret_url]);
    let key = format!("url.{}.insteadOf", f.bare.display());
    git(&f.repo, &["config", &key, secret_url]);
    let published = f.publish(&PublishRequest::default()).unwrap();
    assert_eq!(published.remote, "https://github.com/o/r.git");
    let journal = serde_json::to_string(&f.events()).unwrap();
    assert!(!journal.contains("s3cret-token"), "{journal}");
    assert!(!journal.contains("kevin:"), "{journal}");
}

/// A `gh` that logs its arguments and answers `auth status` with `auth`.
#[cfg(unix)]
fn fake_gh(dir: &Path, auth: i32) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let log = dir.join("gh.log");
    let program = dir.join(format!("gh-{auth}"));
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\necho --- >> '{}'\ncase \"$1\" in\n  auth) exit {auth} ;;\n  pr) echo 'Creating draft pull request'; echo 'https://github.com/o/r/pull/7' ;;\nesac\n",
        log.display(),
        log.display()
    );
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    (program, log)
}

/// `origin` says GitHub; an `insteadOf` sends git to the local bare repository.
#[cfg(unix)]
fn on_github(f: &Fixture) {
    let url = "git@github.com:o/r.git";
    git(&f.repo, &["remote", "set-url", "origin", url]);
    let key = format!("url.{}.insteadOf", f.bare.display());
    git(&f.repo, &["config", &key, url]);
}

#[cfg(unix)]
#[test]
fn without_gh_the_address_of_a_new_pull_request_is_given() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    on_github(&f);
    let published = f.publish(&PublishRequest::default()).unwrap();
    assert_eq!(
        published.pull_request,
        Some(PullRequest::Compare {
            url: "https://github.com/o/r/compare/termorcharness/desk-42?expand=1".into()
        })
    );
    assert_eq!(published.pull_request_error, None);
}

#[cfg(unix)]
#[test]
fn gh_not_signed_in_gives_the_address_and_creates_nothing() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    on_github(&f);
    let (gh, log) = fake_gh(f.dir.path(), 1);
    let tools = PublishTools {
        gh: GhProgram::At(gh),
        timeout: Duration::from_secs(30),
    };
    let published = f
        .harness
        .publish_changes_with(TASK, &PublishRequest::default(), &tools)
        .unwrap();
    assert!(matches!(
        published.pull_request,
        Some(PullRequest::Compare { .. })
    ));
    assert!(published
        .pull_request_error
        .unwrap()
        .contains("pas connecté"));
    let calls = std::fs::read_to_string(log).unwrap();
    assert!(!calls.contains("create"), "{calls}");
}

#[cfg(unix)]
#[test]
fn a_signed_in_gh_opens_a_draft_for_the_branch() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    on_github(&f);
    let (gh, log) = fake_gh(f.dir.path(), 0);
    let tools = PublishTools {
        gh: GhProgram::At(gh),
        timeout: Duration::from_secs(30),
    };
    let request = PublishRequest {
        message: Some("--title piège\n\ncorps".into()),
        ..Default::default()
    };
    let published = f
        .harness
        .publish_changes_with(TASK, &request, &tools)
        .unwrap();
    assert_eq!(
        published.pull_request,
        Some(PullRequest::Draft {
            url: "https://github.com/o/r/pull/7".into()
        })
    );
    let calls = std::fs::read_to_string(log).unwrap();
    let create: Vec<&str> = calls.split("---\n").nth(1).unwrap().lines().collect();
    assert_eq!(
        &create[..5],
        [
            "pr",
            "create",
            "--draft",
            "--repo=github.com/o/r",
            "--head=termorcharness/desk-42"
        ]
    );
    assert_eq!(create[5], "--title=--title piège");
    assert!(create.iter().any(|a| a.starts_with("--body=corps")));
    let (_, payload) = f.events().pop().unwrap();
    assert_eq!(payload["pullRequest"]["kind"], "draft");
    assert_eq!(
        payload["pullRequest"]["url"],
        "https://github.com/o/r/pull/7"
    );
}

/// Fake, of no known token format: only the secret file makes it secret.
const VALUE: &str = "Tr0ub4dor-and-3-horses";

fn base64(text: &str) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = text.as_bytes();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
        out.extend(std::iter::repeat_n('=', 3 - chunk.len()));
    }
    out
}

/// Nothing of a refusal reached a branch, `origin` or the journal: no value either.
fn nothing_left(f: &Fixture, before: &[String]) {
    assert_eq!(f.user_state(), before);
    assert!(git_fails(
        &f.bare,
        &["rev-parse", "--verify", "refs/heads/termorcharness/desk-42"]
    ));
    let reversed: String = VALUE.chars().rev().collect();
    for (kind, payload) in f.events() {
        let text = payload.to_string();
        assert!(
            !text.contains(VALUE) && !text.contains(&base64(VALUE)) && !text.contains(&reversed),
            "a value in {kind}"
        );
    }
}

#[test]
fn a_secret_file_the_change_adds_is_refused_even_with_the_override() {
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    std::fs::create_dir_all(f.worktree.path.join("deploy")).unwrap();
    f.change("deploy/.npmrc", "//registry/:_authToken=abc\n");
    f.change(".env", &format!("TOKEN={VALUE}\n"));
    f.harness
        .record(
            TASK,
            None,
            "task.tainted",
            json!({ "source": { "kind": "file" } }),
        )
        .unwrap();
    let before = f.user_state();
    let request = PublishRequest {
        allow_tainted: true,
        ..Default::default()
    };
    let said = reason(f.publish(&request));
    assert!(
        said.contains(".env") && said.contains("deploy/.npmrc"),
        "{said}"
    );
    assert!(said.contains("Aucune option"), "{said}");
    assert!(!said.contains(VALUE));
    nothing_left(&f, &before);
    let (kind, payload) = f.events().pop().unwrap();
    assert_eq!(kind, "task.publish_refused");
    assert_eq!(payload["secretPathCount"], 2);
    assert_eq!(payload["allowedTainted"], true);
}

#[test]
fn a_path_under_a_protected_secret_path_is_refused() {
    // `.env` is protected and secret: a folder of that name is too.
    let f = Fixture::new(true);
    std::fs::create_dir_all(f.worktree.path.join(".env")).unwrap();
    f.change(".env/prod.txt", "x\n");
    let before = f.user_state();
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains(".env/prod.txt"), "{said}");
    nothing_left(&f, &before);
}

#[test]
fn a_secret_file_unchanged_by_the_task_does_not_block() {
    let env = format!("TOKEN={VALUE}\n");
    let f = Fixture::with_base(true, &[(".env", env.as_bytes()), ("keys/id_rsa", b"KEY\n")]);
    f.change("data.csv", "a,b\n3,4\n");
    let published = f.publish(&PublishRequest::default()).unwrap();
    assert_eq!(published.files, ["data.csv"]);
    let scan = &published.secret_scan;
    assert!(scan.secret_files >= 1, "{scan:?}");
    assert_eq!((scan.scanned_files, scan.unscanned_count), (1, 0));
    let (_, payload) = f.events().pop().unwrap();
    assert_eq!(payload["secretScan"]["scannedFiles"], 1);
    // A deletion publishes nothing secret either.
    let f = Fixture::with_base(true, &[(".env", env.as_bytes())]);
    std::fs::remove_file(f.worktree.path.join(".env")).unwrap();
    f.change("data.csv", "a,b\n5,6\n");
    let published = f.publish(&PublishRequest::default()).unwrap();
    let mut files = published.files.clone();
    files.sort();
    assert_eq!(files, [".env", "data.csv"]);
}

#[test]
fn a_known_secret_value_in_the_published_content_is_refused_in_any_form() {
    let env = format!("TOKEN={VALUE}\n");
    // The value of the task folder's `.env`, base64-encoded in a text file.
    let f = Fixture::with_base(true, &[(".env", env.as_bytes())]);
    f.change("notes.md", &format!("config: {}\n", base64(VALUE)));
    let before = f.user_state();
    let said = reason(f.publish(&PublishRequest {
        allow_tainted: true,
        ..Default::default()
    }));
    assert!(said.contains("notes.md") && said.contains(".env"), "{said}");
    assert!(said.contains("Aucune option"), "{said}");
    nothing_left(&f, &before);
    let (_, payload) = f.events().pop().unwrap();
    assert_eq!(payload["secretValues"][0]["path"], "notes.md");
    assert_eq!(payload["secretValues"][0]["file"], ".env");

    // As is, inside a binary file.
    let f = Fixture::with_base(true, &[(".env", env.as_bytes())]);
    let mut bytes = vec![0u8, 159, 146, 150, 255];
    bytes.extend_from_slice(VALUE.as_bytes());
    bytes.extend_from_slice(&[0, 1, 2]);
    std::fs::write(f.worktree.path.join("blob.bin"), &bytes).unwrap();
    f.change("other.txt", "x\n");
    let before = f.user_state();
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("blob.bin"), "{said}");
    nothing_left(&f, &before);

    // Reversed, from the project's own `.env`, which the worktree does not have.
    let f = Fixture::new(true);
    std::fs::write(f.repo.join(".env"), &env).unwrap();
    let reversed: String = VALUE.chars().rev().collect();
    f.change("new.txt", &format!("{reversed}\n"));
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("new.txt"), "{said}");
}

/// A base holding `.env` and a sample file that already shows its value.
fn fixture_with_a_value_in_the_base() -> Fixture {
    let env = format!("TOKEN={VALUE}\n");
    let sample = format!("# sample\ntoken = {VALUE}\n");
    Fixture::with_base(
        true,
        &[
            (".env", env.as_bytes()),
            ("config/sample.txt", sample.as_bytes()),
        ],
    )
}

#[test]
fn a_value_a_modified_file_already_held_at_a_base_on_origin_is_published() {
    let f = fixture_with_a_value_in_the_base();
    // The task edits the file around the value, which stays where `origin` shows it.
    f.change(
        "config/sample.txt",
        &format!("# sample, revised\ntoken = {VALUE}\nretries = 3\n"),
    );
    let published = f.publish(&PublishRequest::default()).unwrap();
    assert_eq!(published.files, ["config/sample.txt"]);
    let scan = &published.secret_scan;
    assert_eq!(scan.already_published, ["config/sample.txt"]);
    assert_eq!(scan.already_published_count, 1);
    let (kind, payload) = f.events().pop().unwrap();
    assert_eq!(kind, "task.changes_published");
    assert_eq!(
        payload["secretScan"]["alreadyPublished"],
        json!(["config/sample.txt"])
    );
    assert!(!payload.to_string().contains(VALUE));
    // A publication without such a file says nothing of it, as before.
    let f = Fixture::new(true);
    f.change("new.txt", "x\n");
    f.publish(&PublishRequest::default()).unwrap();
    let (_, payload) = f.events().pop().unwrap();
    assert!(payload["secretScan"].get("alreadyPublished").is_none());
    assert!(payload["secretScan"].get("alreadyPublishedCount").is_none());
}

#[test]
fn a_value_new_to_the_file_or_in_a_new_form_is_still_refused() {
    // The same value, now also base64-encoded in the file that held it as is.
    let f = fixture_with_a_value_in_the_base();
    f.change(
        "config/sample.txt",
        &format!("token = {VALUE}\nencoded = {}\n", base64(VALUE)),
    );
    let before = f.user_state();
    let said = reason(f.publish(&PublishRequest {
        allow_tainted: true,
        ..Default::default()
    }));
    assert!(said.contains("config/sample.txt"), "{said}");
    assert!(said.contains("Aucune option"), "{said}");
    nothing_left(&f, &before);

    // One file held it already, another gets it: only the second is named, and
    // nothing is published.
    let f = fixture_with_a_value_in_the_base();
    f.change("config/sample.txt", &format!("token = {VALUE}\n# kept\n"));
    f.change("data.csv", &format!("a,b\n{VALUE},2\n"));
    let before = f.user_state();
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("data.csv"), "{said}");
    assert!(!said.contains("config/sample.txt"), "{said}");
    nothing_left(&f, &before);
    let (_, payload) = f.events().pop().unwrap();
    assert_eq!(payload["secretValuePathCount"], 1);
    assert_eq!(
        payload["secretScan"]["alreadyPublished"],
        json!(["config/sample.txt"])
    );
}

#[test]
fn a_value_held_at_a_base_origin_does_not_have_is_still_refused() {
    let f = fixture_with_a_value_in_the_base();
    // As a project whose base commit was never pushed nor fetched.
    git(&f.repo, &["update-ref", "-d", "refs/remotes/origin/main"]);
    f.change("config/sample.txt", &format!("token = {VALUE}\n# kept\n"));
    let before = f.user_state();
    let said = reason(f.publish(&PublishRequest::default()));
    assert!(said.contains("config/sample.txt"), "{said}");
    assert!(said.contains("n’est pas connu sur origin"), "{said}");
    nothing_left(&f, &before);
    let (kind, payload) = f.events().pop().unwrap();
    assert_eq!(kind, "task.publish_refused");
    assert_eq!(payload["heldAtBase"], json!(["config/sample.txt"]));
    assert_eq!(payload["baseOnOrigin"], false);
    assert!(payload["secretScan"].get("alreadyPublished").is_none());
}

#[test]
fn the_scan_finds_a_value_across_chunks_and_says_what_it_did_not_read() {
    let env = format!("TOKEN={VALUE}\n");
    let f = Fixture::with_base(true, &[(".env", env.as_bytes())]);
    // The value straddles the first chunk's end.
    let mut big = vec![b'a'; 1024 * 1024 - 5];
    big.extend_from_slice(VALUE.as_bytes());
    big.extend_from_slice(b"tail");
    std::fs::write(f.worktree.path.join("big.txt"), &big).unwrap();
    std::fs::write(f.worktree.path.join("small.txt"), "rien\n").unwrap();
    let checkpoint = f.change("z.txt", "z\n");
    let entries =
        termorcharness_git::publish::added_or_modified(&f.repo, &f.worktree.base, &checkpoint)
            .unwrap();
    let wt: &Path = &f.worktree.path;
    let known = guard::known_values(&[wt], None);
    assert_eq!(known.files, 1);
    let unbounded = (u64::MAX, u64::MAX, Duration::from_secs(30));
    let guard::Scanned {
        found,
        report: scan,
        ..
    } = guard::scan(&f.repo, &entries, &known, unbounded).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].path, "big.txt");
    assert_eq!((scan.scanned_files, scan.unscanned_count), (3, 0));

    // A blob bound: the big file is read in part and named; the others are whole.
    let guard::Scanned {
        found,
        report: scan,
        ..
    } = guard::scan(
        &f.repo,
        &entries,
        &known,
        (1000, u64::MAX, Duration::from_secs(30)),
    )
    .unwrap();
    assert!(found.is_empty());
    assert_eq!(scan.unscanned, ["big.txt"]);
    assert_eq!(scan.scanned_files, 2);

    // No time at all: nothing read, everything named.
    let scan = guard::scan(
        &f.repo,
        &entries,
        &known,
        (u64::MAX, u64::MAX, Duration::ZERO),
    )
    .unwrap()
    .report;
    assert_eq!((scan.scanned_files, scan.unscanned_count), (0, 3));

    // Without any known value, nothing is read and nothing is said missing.
    let empty = guard::known_values(&[], None);
    let scan = guard::scan(&f.repo, &entries, &empty, unbounded)
        .unwrap()
        .report;
    assert_eq!((scan.scanned_files, scan.unscanned_count), (0, 0));
}
