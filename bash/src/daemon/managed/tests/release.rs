use super::*;

const PREVIEW: &str = "harness_worktree_release_preview";
const FREE: &str = "harness_worktree_release";
const RESTORE: &str = "harness_resume_managed_worktree";

impl Fixture {
    fn rpc(&self, method: &str, params: Value) -> Answer {
        self.daemon.request(method, &params, &self.writer)
    }

    fn preview(&self) -> Value {
        self.rpc(
            PREVIEW,
            json!({"taskId":"checked","expectedCreated":42,"expectedCreatedMs":876}),
        )
        .unwrap()
    }

    fn release(&self, token: &Value) -> Value {
        self.rpc(
            FREE,
            json!({"taskId":"checked","previewToken":token,"discardIgnored":false}),
        )
        .unwrap()
    }

    fn events(&self) -> Vec<Value> {
        self.rpc(
            "harness_journal",
            json!({"taskId":"checked","kinds":[
                "task.created","task.worktree_release_started","task.worktree_released",
                "task.worktree_release_cancelled","task.worktree_recreated"
            ]}),
        )
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
    }
}

#[test]
fn managed_worktree_release_rechecks_closed_state_and_names_new_files_without_removing_them() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    f.session(|s| s.state = "idle");
    let preview = f.preview();
    assert_eq!(preview["taskClosed"], false);
    assert_eq!(preview["path"], json!(folder));
    assert_eq!(preview["managed"], true);
    assert_eq!(
        preview["guarantees"],
        json!({"exclusive":true,"revalidated":true,"keepsOnDrift":true})
    );
    let token = &preview["previewToken"];
    assert!(token.as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(f.release(token)["reason"], "not_closed");
    f.rpc("harness_close", json!({"taskId":"checked"})).unwrap();
    fs::write(folder.join("new.txt"), b"keep me").unwrap();
    let answer = f.release(token);
    assert_eq!(answer["outcome"], "kept");
    assert_eq!(answer["reason"], "changed");
    assert!(answer["detail"].as_str().unwrap().contains("new.txt"));
    assert_eq!(fs::read(folder.join("new.txt")).unwrap(), b"keep me");
    assert_eq!(f.events().len(), 1);
    let dirty = f.preview();
    assert_eq!(dirty["untracked"], json!(["new.txt"]));
    assert!(dirty["previewToken"].is_null());
}

#[test]
fn managed_worktree_release_survives_restart_without_a_second_removal_or_automatic_resume() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    let before = f.events();
    let preview = f.preview();
    let answer = f.release(&preview["previewToken"]);
    assert_eq!(answer["outcome"], "released");
    assert_eq!(answer["path"], json!(folder));
    assert_eq!(answer["checkpoint"], preview["head"]);
    assert!(answer["receipt"].is_string());
    assert!(!folder.exists());
    assert!(f.repo.join("src/file").is_file());
    f.reload();
    let events = f.events();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["kind"], "task.worktree_released");
    assert_eq!(events[1]["kind"], "task.worktree_release_started");
    assert_eq!(events[2], before[0]);
    assert_eq!(events[0]["payload"], events[1]["payload"]);
    assert_eq!(events[0]["payload"]["path"], json!(folder));
    assert_eq!(events[0]["payload"]["checkpoint"], answer["checkpoint"]);
    assert_eq!(f.release(&preview["previewToken"]), answer);
    assert_eq!(f.preview()["released"]["receipt"], answer["receipt"]);
    for method in [
        "harness_resume",
        "harness_send",
        "harness_delete",
        "harness_session_folder",
        "harness_changes",
    ] {
        let request = json!({"taskId":"checked","permissionMode":"plan","consigne":"do not send"});
        assert!(f.rpc(method, request).is_err(), "{method}");
    }
    assert_eq!(f.events(), events);
    assert!(!folder.exists());
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("other"), "unrelated").unwrap();
    let request = json!({"taskId":"checked","engine":"claude-bash","permissionMode":"plan",
        "consigne":"resume","idempotencyKey":"reopen","expectedRelease":{
        "expectedCreated":42,"expectedCreatedMs":876,"receipt":answer["receipt"],"checkpoint":answer["checkpoint"]
    }});
    assert!(f.rpc(RESTORE, request).is_err());
    assert_eq!(fs::read(folder.join("other")).unwrap(), b"unrelated");
    assert_eq!(f.events(), events);
}

#[test]
fn managed_worktree_release_rejects_missing_or_downgraded_proof() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    assert!(f.rpc(PREVIEW, json!({"taskId":"checked"})).is_err());
    assert!(
        f.rpc(
            PREVIEW,
            json!({"taskId":"checked","expectedCreated":43,"expectedCreatedMs":876})
        )
        .is_err()
    );
    assert!(f.rpc(FREE, json!({"taskId":"checked"})).is_err());
    let token = f.preview()["previewToken"].clone();
    assert!(
        f.rpc(
            FREE,
            json!({"taskId":"checked","previewToken":token,"discardIgnored":true})
        )
        .is_err()
    );
    f.reload();
    assert_eq!(f.release(&token)["reason"], "expired");
    f.session(|s| s.managed = None);
    assert!(f.preview()["previewToken"].is_null());
    assert!(folder.exists());
}

#[test]
fn managed_checkout_has_restorable_plain_metadata_and_moves_cannot_overwrite() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    let dir = os::preview::Dir::root(&folder).unwrap();
    let (_, mode) = dir.plain_dir().unwrap();
    let child = dir.child("src").unwrap();
    let (_, file_mode) = child.plain_file("file").unwrap();
    let another = dir.new_dir("new", mode).unwrap();
    another.new_file("note", b"keep", file_mode).unwrap();
    let other = dir.new_dir("other", mode).unwrap();
    assert!(dir.move_new("new", &dir, "other").is_err());
    dir.move_new("new", &other, "safe").unwrap();
    let id = another.plain_file("note").unwrap().0;
    assert!(another.remove_known("note", "changed", false).is_err());
    another.remove_known("note", &id, false).unwrap();
    assert!(other.child("safe").unwrap().absent("note"));
}

use crate::daemon::managed::release::CUT;

const STOPPED_HERE: &str = "Stopped after a durable step";

impl Fixture {
    fn confirm(&self) -> (Value, Value) {
        let token = self.preview()["previewToken"].clone();
        assert!(token.is_string());
        let reply = self.release(&token);
        assert_eq!(reply["outcome"], "released", "{reply}");
        (token, reply)
    }

    fn home(&self) -> PathBuf {
        self.daemon.state.lock().unwrap().sessions["checked"]
            .runs
            .clone()
    }

    fn saved(&self) -> Value {
        serde_json::from_slice(&fs::read(self.home().join("session.json")).unwrap()).unwrap()
    }

    fn phase_path(&self, which: &str) -> PathBuf {
        let record = self.saved();
        let phase = &record["managedWorktree"]["release"];
        if which == "held" {
            self.home()
                .join(format!("held-{}", phase["nonce"].as_str().unwrap()))
        } else {
            self.home().join(phase["stage"].as_str().unwrap())
        }
    }

    fn cut_free(&self, point: &'static str) -> Value {
        let token = self.preview()["previewToken"].clone();
        CUT.set(Some(point));
        let result = self.rpc(FREE, json!({"taskId":"checked","previewToken":token}));
        assert_eq!(result, Err(STOPPED_HERE.into()), "{point}");
        token
    }

    fn cut_restore(&self, point: &'static str, request: &Value) {
        CUT.set(Some(point));
        let result = self.rpc(RESTORE, request.clone());
        assert_eq!(result, Err(STOPPED_HERE.into()), "{point}");
    }
}

fn resume(reply: &Value) -> Value {
    json!({"taskId":"checked","permissionMode":"plan","engine":"claude-bash",
        "consigne":"Continue","attended":true,"idempotencyKey":"reopen",
        "expectedRelease":{"receipt":reply["receipt"],"checkpoint":reply["checkpoint"],
            "expectedCreated":42,"expectedCreatedMs":876}})
}

#[test]
fn crashes_before_release_restore_the_original_and_its_late_edits_without_readmitting() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    for point in ["start", "move"] {
        let f = Fixture::project();
        let folder = f.checkout();
        let original = files::fingerprint(&folder).unwrap();
        let token = f.cut_free(point);
        let location = if point == "move" {
            f.phase_path("held")
        } else {
            folder.clone()
        };
        fs::write(location.join("late.txt"), b"after the last read").unwrap();
        assert_eq!(f.saved()["folder"], json!(f.home().join("session.json")));
        assert!(
            f.rpc(
                "harness_delete",
                json!({"taskId":"checked","discardWorktree":true})
            )
            .is_err()
        );
        f.reload();
        assert_eq!(files::fingerprint(&folder), Some(original));
        assert_eq!(
            fs::read(folder.join("late.txt")).unwrap(),
            b"after the last read"
        );
        assert!(!f.admin(&folder).join("locked").exists());
        assert_eq!(f.saved()["folder"], json!(folder));
        assert_eq!(f.release(&token)["reason"], "expired");
        assert_eq!(f.events()[0]["kind"], "task.worktree_release_cancelled");
        f.reload();
        assert_eq!(f.events().len(), 3);
    }
}

#[test]
fn an_occupied_name_prevents_even_rollback_until_the_name_is_free() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    f.cut_free("move");
    let held = f.phase_path("held");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("foreign"), b"keep").unwrap();
    f.reload();
    assert_eq!(f.events()[0]["kind"], "task.worktree_release_started");
    assert_eq!(fs::read(folder.join("foreign")).unwrap(), b"keep");
    assert_eq!(fs::read(held.join("src/file")).unwrap(), b"hello\n");
    assert!(
        f.rpc("harness_session_folder", json!({"taskId":"checked"}))
            .is_err()
    );
    let foreign = f._tmp.path().join("foreign");
    fs::rename(&folder, &foreign).unwrap();
    f.reload();
    assert_eq!(fs::read(folder.join("src/file")).unwrap(), b"hello\n");
    assert_eq!(fs::read(foreign.join("foreign")).unwrap(), b"keep");
}

#[test]
fn committed_release_can_finish_partial_cleanup_but_never_erases_unproven_data() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    for edited in [false, true] {
        let f = Fixture::project();
        let folder = f.checkout();
        let token = f.cut_free("released");
        let held = f.phase_path("held");
        fs::remove_file(held.join(".gitignore")).unwrap();
        if edited {
            fs::write(held.join("src/file"), b"other").unwrap();
        }
        f.reload();
        assert_eq!(held.exists(), edited);
        assert!(!folder.exists());
        let reply = f.release(&token);
        assert_eq!(reply["outcome"], "released");
        if edited {
            assert!(f.rpc(RESTORE, resume(&reply)).is_err());
            assert_eq!(fs::read(held.join("src/file")).unwrap(), b"other");
            assert!(!folder.exists());
        }
        f.reload();
        assert_eq!(f.events().len(), 3);
    }
}

#[test]
fn guarded_restore_has_no_implicit_turn_even_across_each_publication_cut() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    for point in ["staged", "published", "unlock", "active"] {
        let f = Fixture::project();
        let folder = f.checkout();
        let original = files::fingerprint(&folder).unwrap();
        let (token, reply) = f.confirm();
        let request = resume(&reply);
        f.cut_restore(point, &request);
        let stage = (point == "staged").then(|| f.phase_path("stage"));
        f.reload();
        let mut other = request.clone();
        other["idempotencyKey"] = json!("unrelated");
        if let Some(stage) = stage {
            assert!(!folder.exists());
            assert!(!stage.exists());
            assert_eq!(f.events()[0]["kind"], "task.worktree_released");
            assert!(
                f.rpc(
                    "harness_resume",
                    json!({"taskId":"checked","consigne":"do not send","permissionMode":"plan"})
                )
                .is_err()
            );
            f.cut_restore("active", &other);
        } else {
            assert_eq!(
                f.rpc(RESTORE, other),
                Err("Managed resume refused: staleReceipt".into())
            );
        }
        assert!(folder.is_dir());
        assert_ne!(files::fingerprint(&folder), Some(original));
        assert_eq!(fs::read(folder.join("src/file")).unwrap(), b"hello\n");
        assert_eq!(f.report()["status"], "verified");
        assert!(!f.admin(&folder).join("locked").exists());
        assert_eq!(f.events().len(), 4);
        assert_eq!(f.events()[0]["kind"], "task.worktree_recreated");
        assert_eq!(f.saved()["turns"], 0);
        f.reload();
        assert_eq!(f.release(&token)["reason"], "expired");
        assert_eq!(f.report()["status"], "verified");
        assert!(folder.exists());
    }
}

#[test]
fn old_receipts_wrong_origins_and_replacements_do_not_publish_a_checkout() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    let (_, reply) = f.confirm();
    let request = resume(&reply);
    for (field, other) in [
        ("receipt", json!("release-1")),
        ("checkpoint", json!("different")),
        ("expectedCreated", json!(43)),
        ("expectedCreatedMs", json!(875)),
    ] {
        let mut invalid = request.clone();
        invalid["expectedRelease"][field] = other;
        assert_eq!(
            f.rpc(RESTORE, invalid),
            Err("Managed resume refused: staleReceipt".into())
        );
    }
    for (field, other) in [
        ("origin", json!("MCP")),
        ("attended", json!(false)),
        ("unattended", json!(true)),
        ("idempotencyKey", Value::Null),
        ("engine", json!("codex-bash")),
        ("account", json!("other")),
    ] {
        let mut invalid = request.clone();
        invalid[field] = other;
        assert!(f.rpc(RESTORE, invalid).is_err());
    }
    for method in [
        "harness_resume",
        "harness_send",
        "harness_start",
        "harness_send_fresh",
    ] {
        assert!(f.rpc(method, request.clone()).is_err());
    }
    let old = f._tmp.path().join("old-project");
    fs::rename(&f.repo, &old).unwrap();
    fs::create_dir(&f.repo).unwrap();
    fs::write(f.repo.join("other"), "unrelated").unwrap();
    assert!(f.rpc(RESTORE, request.clone()).is_err());
    assert_eq!(fs::read(f.repo.join("other")).unwrap(), b"unrelated");
    assert!(!folder.exists());
    fs::rename(&f.repo, f._tmp.path().join("different-project")).unwrap();
    fs::rename(&old, &f.repo).unwrap();
    fs::create_dir(&folder).unwrap();
    assert_eq!(
        f.rpc(RESTORE, request.clone()),
        Err("Managed resume refused: occupied".into())
    );
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    fs::remove_dir(&folder).unwrap();
    f.cut_restore("active", &request);
    let (_, next) = f.confirm();
    assert_ne!(next["receipt"], reply["receipt"]);
    assert_eq!(
        f.rpc(RESTORE, request),
        Err("Managed resume refused: staleReceipt".into())
    );
    assert!(!folder.exists());
}

#[test]
fn suspended_folders_do_not_accept_readers_starts_or_legacy_deletions() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    let token = f.preview()["previewToken"].clone();
    let project = os::preview::Dir::root(&f.repo.join(".git"))
        .unwrap()
        .project_lock(false)
        .unwrap();
    assert_eq!(f.release(&token)["reason"], "busy");
    drop(project);
    let access = f.daemon.exclusive("checked").unwrap();
    for method in [
        "harness_session_folder",
        "harness_changes",
        "harness_delete",
        "harness_close",
    ] {
        assert_eq!(
            f.rpc(method, json!({"taskId":"checked"})),
            Err("Managed worktree: busy".into())
        );
    }
    assert_eq!(f.events().len(), 1);
    drop(access);
    let reply = f.release(&token);
    assert_eq!(reply["outcome"], "released");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("third-party"), b"retained").unwrap();
    assert_eq!(
        f.rpc(
            "harness_catalog",
            json!({"folder":folder,"engine":"claude-bash"})
        ),
        Err("Managed worktree: reserved".into())
    );
    assert_eq!(
        f.rpc(
            "harness_folder_kind",
            json!({"folder":folder,"managedWorktree":true})
        ),
        Err("Managed worktree: reserved".into())
    );
    assert!(f.daemon.reserve("later", false));
    let attempt = f.rpc(
        "harness_start",
        json!({"taskId":"later","engine":"claude-bash","repo":folder,
        "consigne":"do not send","permissionMode":"plan"}),
    );
    f.daemon.release("later");
    assert_eq!(attempt, Err("Managed worktree: reserved".into()));
    // A previous daemon may have rewritten a record without the new fields.
    // The sentinel must still prevent deletion or exposure of its private path.
    let mut record = f.saved();
    record.as_object_mut().unwrap().remove("managedWorktree");
    fs::write(
        f.home().join("session.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    f.reload();
    for method in [
        "harness_session_folder",
        "harness_changes",
        "harness_delete",
    ] {
        assert!(
            f.rpc(method, json!({"taskId":"checked","discardWorktree":true}))
                .is_err()
        );
    }
    assert_eq!(fs::read(folder.join("third-party")).unwrap(), b"retained");
}

#[test]
fn release_refuses_private_ignored_modified_or_replaced_files_and_stale_turns() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    let token = f.preview()["previewToken"].clone();
    fs::write(folder.join(".env"), "example only").unwrap();
    let blocked = f.preview();
    assert!(blocked["previewToken"].is_null());
    assert!(!blocked.to_string().contains(".env"));
    assert!(!f.release(&token).to_string().contains(".env"));
    fs::remove_file(folder.join(".env")).unwrap();
    fs::write(folder.join("target"), b"ignored").unwrap();
    assert!(f.preview()["previewToken"].is_null());
    assert_eq!(f.release(&token)["outcome"], "kept");
    assert_eq!(fs::read(folder.join("target")).unwrap(), b"ignored");
    fs::remove_file(folder.join("target")).unwrap();
    let path = folder.join("src/file");
    fs::write(&path, b"other\n").unwrap();
    assert_eq!(f.preview()["tracked"], json!(["src/file"]));
    fs::rename(&path, f._tmp.path().join("original")).unwrap();
    fs::write(&path, b"hello\n").unwrap();
    assert_eq!(f.release(&token)["reason"], "changed");
    let token = f.preview()["previewToken"].clone();
    f.session(|s| s.turns += 1);
    assert_eq!(f.release(&token)["reason"], "changed");
    assert_eq!(f.events().len(), 1);
    assert!(folder.is_dir());
}

#[test]
fn restoration_uses_the_registered_checkpoint_and_preserves_binary_bytes_and_mode() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let executable = f.repo.join("src/raw");
    fs::write(&executable, [255, 0, 10, 13, 0, 1]).unwrap();
    os::set_executable(&executable).unwrap();
    f.git(&["add", "src/raw"]);
    f.git(&["commit", "-qm", "binary"]);
    let folder = f.checkout();
    let root = os::preview::Dir::root(&folder).unwrap();
    let mode = root.child("src").unwrap().plain_file("raw").unwrap().1;
    drop(root);
    let (_, reply) = f.confirm();
    fs::write(&executable, b"different head").unwrap();
    f.git(&["add", "src/raw"]);
    f.git(&["commit", "-qm", "advance"]);
    f.reload();
    let locked = f.admin(&folder).join("locked");
    let held = fs::read(&locked).unwrap();
    fs::write(&locked, "not mine").unwrap();
    assert!(f.rpc(RESTORE, resume(&reply)).is_err());
    assert_eq!(fs::read(&locked).unwrap(), b"not mine");
    assert!(!folder.exists());
    fs::write(&locked, held).unwrap();
    f.cut_restore("active", &resume(&reply));
    assert_eq!(
        fs::read(folder.join("src/raw")).unwrap(),
        [255, 0, 10, 13, 0, 1]
    );
    assert_eq!(fs::read(executable).unwrap(), b"different head");
    assert_eq!(f.report()["status"], "verified");
    let root = os::preview::Dir::root(&folder).unwrap();
    assert_eq!(
        root.child("src").unwrap().plain_file("raw").unwrap().1,
        mode
    );
    assert_eq!(
        fs::read_to_string(f.admin(&folder).join("HEAD"))
            .unwrap()
            .trim(),
        reply["checkpoint"]
    );
    assert_eq!(
        f.events().last().unwrap()["payload"]["worktree"],
        json!(folder)
    );
}

#[test]
fn unpublished_stage_with_an_unexpected_file_is_neither_erased_nor_published() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    let (_, reply) = f.confirm();
    let request = resume(&reply);
    f.cut_restore("staged", &request);
    let stage = f.phase_path("stage");
    fs::write(stage.join("extra"), b"keep").unwrap();
    f.reload();
    assert!(f.rpc(RESTORE, request).is_err());
    assert_eq!(fs::read(stage.join("extra")).unwrap(), b"keep");
    assert!(!folder.exists());
    assert_eq!(f.events()[0]["kind"], "task.worktree_released");
}
