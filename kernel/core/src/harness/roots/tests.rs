use super::*;
use crate::harness::placement::Placement;
use crate::harness::{EventSink, HarnessConfig, Identity};
use crate::permissions::{Decision, PermissionMode, StaticApprover};
use crate::root_ledger::Step;
use std::fs;
use std::sync::Arc;

struct Silent;
impl EventSink for Silent {
    fn publish(&self, _: &Event) {}
}

/// A task of a folder and one additional folder, without its kernel: the journal and the
/// files are what a stop leaves.
struct Cut {
    _dir: tempfile::TempDir,
    folder: PathBuf,
    grant: DirectoryGrant,
    harness: Harness,
}

const TASK: &str = "desk-cut";

impl Cut {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let folder = orcharness_kernel_platform::canonicalize(&folder).unwrap();
        fs::write(folder.join("file"), "before").unwrap();
        let grant = DirectoryGrant::capture(&folder).unwrap().asked();
        let config = HarnessConfig::new(dir.path().join("data"));
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(Silent),
        )
        .unwrap();
        let created = json!({ "repo": "/project", "extraDirectoryGrants": [grant] });
        harness.record(TASK, None, "task.created", created).unwrap();
        Self {
            _dir: dir,
            folder,
            grant,
            harness,
        }
    }

    fn intent(&self, before: &str, after: &str) -> i64 {
        let keep = |text: &str| self.harness.keep_blob(TASK, text.as_bytes()).unwrap();
        let intent = Intent {
            root_id: root_id(&self.grant),
            path: "file".into(),
            before: Some(keep(before)),
            after: keep(after),
            tool_id: "t".into(),
        };
        let event = self.harness.record(TASK, Some(1), INTENT, intent.record());
        event.unwrap().seq
    }

    fn view(&self) -> RootView {
        let views = self.harness.session_roots(TASK).unwrap().unwrap();
        views.into_iter().nth(1).unwrap()
    }

    fn restore(&self, key: &str) -> RootOutcome {
        let id = root_id(&self.grant);
        let seq = self.view().seq;
        self.harness.restore_root(TASK, &id, seq, key).unwrap()
    }

    fn text(&self) -> String {
        fs::read_to_string(self.folder.join("file")).unwrap()
    }
}

/// A stop right after the intent wrote nothing: the task has nothing there. One right after
/// the write did: the file is the task's, and goes back. Any other content is nobody's.
#[test]
fn a_write_cut_by_a_stop_is_judged_on_the_file() {
    let cut = Cut::new();
    cut.intent("before", "after");
    assert!(cut.view().files.is_empty());
    assert!(matches!(
        cut.restore("k"),
        RootOutcome::Refused {
            code: RootRefusal::Nothing,
            ..
        }
    ));

    fs::write(cut.folder.join("file"), "other").unwrap();
    assert!(cut.view().files[0].drifted);
    assert!(matches!(
        cut.restore("k"),
        RootOutcome::Refused {
            code: RootRefusal::Drifted,
            ..
        }
    ));
    assert_eq!(cut.text(), "other");

    fs::write(cut.folder.join("file"), "after").unwrap();
    assert!(!cut.view().files[0].drifted);
    assert!(matches!(cut.restore("k"), RootOutcome::Restored(_)));
    assert_eq!(cut.text(), "before");
    assert!(cut.view().files.is_empty());
}

/// A restore cut halfway goes on with its own key, and says so to whoever looks.
#[test]
fn a_restore_cut_by_a_stop_goes_on_with_its_key() {
    let cut = Cut::new();
    let written = cut.intent("before", "after");
    fs::write(cut.folder.join("file"), "after").unwrap();
    let id = root_id(&cut.grant);
    let wrote = json!({ "rootId": id, "path": "file", "intentSeq": written });
    cut.harness.record(TASK, Some(1), WROTE, wrote).unwrap();
    let plan = RestoreIntent {
        root_id: id,
        key: "mine".into(),
        files: vec![Step {
            path: "file".into(),
            from: digest(b"after"),
            to: Some(digest(b"before")),
        }],
    };
    let plan = plan.record();
    cut.harness
        .record(TASK, None, RESTORE_INTENT, plan)
        .unwrap();
    assert_eq!(cut.view().restoring.as_deref(), Some("mine"));
    assert!(matches!(
        cut.restore("another"),
        RootOutcome::Refused {
            code: RootRefusal::Changed,
            ..
        }
    ));
    assert_eq!(cut.text(), "after");
    let done = cut.restore("mine");
    assert!(matches!(done, RootOutcome::Restored(_)), "{done:?}");
    assert_eq!(cut.text(), "before");
    assert_eq!(cut.restore("mine"), done);
    assert_eq!(cut.view().restoring, None);
}

/// The task wrote over a change of the user's: what was there first is not theirs to lose.
#[test]
fn a_change_of_the_users_between_two_writes_keeps_the_file() {
    let cut = Cut::new();
    let id = root_id(&cut.grant);
    for (before, after) in [("before", "one"), ("one, then mine", "two")] {
        let seq = cut.intent(before, after);
        let wrote = json!({ "rootId": id, "path": "file", "intentSeq": seq });
        cut.harness.record(TASK, Some(1), WROTE, wrote).unwrap();
    }
    fs::write(cut.folder.join("file"), "two").unwrap();
    assert!(cut.view().files[0].drifted);
    assert!(matches!(
        cut.restore("k"),
        RootOutcome::Refused {
            code: RootRefusal::Drifted,
            ..
        }
    ));
    assert_eq!(cut.text(), "two");
}

/// A version that knows no right by folder refuses the grant instead of writing there.
#[test]
fn the_right_is_in_the_journaled_grant() {
    let cut = Cut::new();
    let journaled = json!(cut.grant);
    assert_eq!(journaled["asked"], true);
    let direct = DirectoryGrant::capture(&cut.folder).unwrap();
    assert!(json!(direct).get("asked").is_none());
    assert_eq!(root_id(&direct), root_id(&cut.grant));
    let _ = (Placement::Folder, Identity::default(), PermissionMode::Auto);
}
