//! The contract a client is written against, through `dispatch` on an open session: a real
//! agent process, a real kernel, two repositories with the same path.
use crate::engines::{self, AccountId};
use crate::hub::TaskState;
use crate::rpc::dispatch;
use crate::HarnessHost;
use orcharness_kernel_core::permissions::PermissionMode;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const TASK: &str = "desk-host-roots";

struct Bench {
    dir: tempfile::TempDir,
    host: HarnessHost,
    api: PathBuf,
    client: PathBuf,
    docs: PathBuf,
}

fn turn(consigne: &str) -> crate::attachments::Turn {
    crate::attachments::Turn {
        runtime: None,
        review: None,
        request_review: false,
        unattended: false,
        attended: true,
        output_schema: None,
        limits: Default::default(),
        consigne: consigne.into(),
        attachments: Vec::new(),
        images: Vec::new(),
        model: None,
        permission_mode: None,
    }
}

impl Bench {
    /// `None` once skipped: turns run cells, which need the sandbox and Python.
    fn new() -> Option<Self> {
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        orcharness_kernel_python::find_python()?;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let at = |name: &str| {
            let folder = dir.path().join(name);
            std::fs::create_dir_all(folder.join("src")).unwrap();
            std::fs::write(folder.join("src/index.rs"), format!("// {name}\n")).unwrap();
            orcharness_kernel_platform::canonicalize(folder).unwrap()
        };
        let (api, client, docs) = (at("api"), at("client"), at("docs"));
        engines::unsandboxed(&data);
        let host = HarnessHost::open(data);
        Some(Self {
            dir,
            host,
            api,
            client,
            docs,
        })
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        dispatch(&self.host, method, params)
    }

    /// Each message of the session writes `text` in `folders`, one after the other.
    fn code(&self, folders: &[&Path], text: &str) -> PathBuf {
        let code = self.dir.path().join("code.py");
        let lines = folders.iter().map(|folder| {
            let path = folder.join("src/index.rs").display().to_string();
            format!(
                "try:\n    orcharness.write_file({path:?}, {text:?})\nexcept Exception:\n    pass\n"
            )
        });
        std::fs::write(&code, lines.collect::<String>()).unwrap();
        code
    }

    fn start(&self, folders: &[&Path], text: &str) {
        let code = format!("FAKE_CODE={}", self.code(folders, text).display());
        let log = self.dir.path().join("agent.log");
        self.host
            .start_keyed(
                TASK.into(),
                &self.api,
                engines::scripted_with("code", &log, &[&code]),
                AccountId::default(),
                None,
                crate::workspace::Placement::Folder,
                PermissionMode::Auto,
                turn("Write"),
                None,
                false,
                None,
                None,
                &[],
                false,
                (&[self.client.clone(), self.docs.clone()], true),
                None,
                false,
                false,
                None,
            )
            .map(drop)
            .unwrap();
    }

    fn until<T>(&self, what: &str, mut found: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(found) = found() {
                return found;
            }
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn card(&self) -> Value {
        let ready = self.host.ready_ref().unwrap();
        self.until("no card", || {
            let card = ready.approver.waiting().into_iter().next()?;
            Some(serde_json::to_value(card).unwrap())
        })
    }

    fn idle(&self) {
        self.until("the turn does not end", || {
            let sessions = self.host.sessions().unwrap();
            (sessions[TASK].view().state == TaskState::Idle).then_some(())
        });
    }

    fn answer(&self, card: &Value, decision: &str, root: Option<&Value>) -> Result<Value, String> {
        let mut params = json!({ "cardId": card["id"], "decision": decision, "scope": "once" });
        if let Some(root) = root {
            params["rootId"] = root.clone();
        }
        self.call("harness_answer", params)
    }

    fn roots(&self) -> Vec<Value> {
        let changes = self.call("harness_changes", json!({ "taskId": TASK }));
        changes.unwrap()["roots"].as_array().unwrap().clone()
    }

    fn restore(&self, root: &Value, seq: &Value, key: &str) -> Value {
        let params = json!({ "taskId": TASK, "rootId": root, "expectedSeq": seq,
                             "idempotencyKey": key });
        self.call("harness_root_restore", params).unwrap()
    }
}

fn index(folder: &Path) -> String {
    std::fs::read_to_string(folder.join("src/index.rs")).unwrap()
}

#[test]
fn an_answer_names_the_folder_its_user_was_shown() {
    let Some(bench) = Bench::new() else { return };
    let status = bench.call("harness_status", json!(null)).unwrap();
    assert_eq!(status["rootAttributionProtocol"], 1);
    bench.start(&[&bench.client, &bench.docs], "// new\n");

    let card = bench.card();
    assert_eq!(card["root"]["path"], json!(bench.client));
    let client = card["root"]["id"].clone();
    // Shown nowhere, or shown for another folder: it stays, and nothing is written.
    for wrong in [
        None,
        Some(json!("primary")),
        Some(json!("x-0000000000000000")),
    ] {
        let refused = bench.answer(&card, "allow", wrong.as_ref()).unwrap_err();
        assert!(refused.contains("one folder"), "{refused}");
    }
    assert!(bench
        .answer(&card, "deny", Some(&json!("primary")))
        .is_err());
    assert_eq!(bench.card()["id"], card["id"]);
    assert_eq!(index(&bench.client), "// client\n");
    bench.answer(&card, "allow", Some(&client)).unwrap();
    assert!(bench.answer(&card, "allow", Some(&client)).is_err());

    let other = bench.until("no second card", || {
        Some(bench.card()).filter(|next| next["id"] != card["id"])
    });
    let docs = other["root"]["id"].clone();
    assert_ne!(docs, client);
    // What was approved for the first is not an answer to this one.
    assert!(bench.answer(&other, "allow", Some(&client)).is_err());
    bench.answer(&other, "deny", None).unwrap();
    bench.idle();
    assert_eq!(index(&bench.client), "// new\n");
    assert_eq!(index(&bench.docs), "// docs\n");
    assert_eq!(index(&bench.api), "// api\n");

    let named = bench
        .call("harness_session_roots", json!({ "taskId": TASK }))
        .unwrap();
    let ids: Vec<_> = named["roots"].as_array().unwrap().iter().collect();
    assert_eq!(ids[0]["rootId"], "primary");
    assert_eq!(ids[0]["primary"], true);
    assert_eq!((&ids[1]["rootId"], &ids[2]["rootId"]), (&client, &docs));
    let kept = super::kept(&bench.api, &[bench.client.clone(), bench.docs.clone()]).unwrap();
    assert_eq!(named["roots"], serde_json::to_value(kept).unwrap());

    let changes = bench.roots();
    assert_eq!(changes.len(), 2);
    let file = &changes[0]["files"][0];
    assert_eq!(
        (&file["path"], &file["status"]),
        (&json!("src/index.rs"), &json!("M"))
    );
    let lines: Vec<_> = file["lines"].as_array().unwrap().iter().collect();
    assert_eq!(
        (&lines[0]["kind"], &lines[0]["text"]),
        (&json!("-"), &json!("// client"))
    );
    assert_eq!(
        (&lines[1]["kind"], &lines[1]["text"]),
        (&json!("+"), &json!("// new"))
    );
    assert_eq!(changes[1]["files"], json!([]));
    // The project's own diff says nothing of the others.
    let whole = bench
        .call("harness_changes", json!({ "taskId": TASK }))
        .unwrap();
    assert_eq!(whole["files"], json!([]));

    // Only the project is published, and by its name.
    for root in [None, Some(&client)] {
        let mut params = json!({ "taskId": TASK });
        if let Some(root) = root {
            params["rootId"] = root.clone();
        }
        let refused = bench.call("harness_publish_changes", params).unwrap_err();
        assert!(
            refused.contains("rootId") || refused.contains("project"),
            "{refused}"
        );
    }
}

#[test]
fn one_folder_goes_back_once_and_never_during_a_turn() {
    let Some(bench) = Bench::new() else { return };
    bench.start(&[&bench.client, &bench.docs], "// one\n");
    for _ in 0..2 {
        let card = bench.card();
        bench
            .answer(&card, "allow", Some(&card["root"]["id"]))
            .unwrap();
        bench.until("the card stays", || {
            let ready = bench.host.ready_ref().unwrap();
            let waiting = ready.approver.waiting();
            waiting
                .iter()
                .all(|next| card["id"] != next.id.as_str())
                .then_some(())
        });
    }
    bench.idle();
    let seen = bench.roots();
    let (client, seq) = (&seen[0]["root"]["rootId"], &seen[0]["seq"]);

    // A turn runs, waiting for its card.
    bench.code(&[&bench.docs], "// two\n");
    let sent = json!({ "taskId": TASK, "consigne": "Again", "attachments": [] });
    bench.call("harness_send", sent).unwrap();
    let card = bench.card();
    let params = json!({ "taskId": TASK, "rootId": client, "expectedSeq": seq,
                         "idempotencyKey": "k" });
    let refused = bench.call("harness_root_restore", params).unwrap_err();
    assert!(refused.contains("still working"), "{refused}");
    bench.answer(&card, "deny", None).unwrap();
    bench.idle();

    let stale = bench.restore(client, &json!(0), "k");
    assert_eq!(
        (&stale["status"], &stale["code"]),
        (&json!("refused"), &json!("changed"))
    );
    let done = bench.restore(client, seq, "k");
    assert_eq!(done["status"], "restored", "{done}");
    assert_eq!(done["files"], json!(["src/index.rs"]));
    assert_eq!(index(&bench.client), "// client\n");
    assert_eq!(index(&bench.docs), "// one\n");
    assert_eq!(bench.restore(client, seq, "k"), done);
    let nothing = bench.restore(client, &done["seq"], "another");
    assert_eq!(nothing["code"], "nothing");

    // From another process, on the closed session: the rights and the receipt are the same.
    bench
        .call("harness_close", json!({ "taskId": TASK }))
        .unwrap();
    bench.until("the session does not close", || {
        let sessions = bench.host.sessions().unwrap();
        let open = sessions.get(TASK).map(|session| session.view().state);
        matches!(open, None | Some(TaskState::Closed)).then_some(())
    });
    assert_eq!(bench.restore(client, seq, "k"), done);
    std::fs::write(bench.docs.join("src/index.rs"), "// mine\n").unwrap();
    let docs = &bench.roots()[1];
    assert_eq!(docs["drifted"], json!(["src/index.rs"]));
    let kept = bench.restore(&docs["root"]["rootId"], &docs["seq"], "docs");
    assert_eq!(
        (&kept["code"], &kept["paths"]),
        (&json!("drifted"), &json!(["src/index.rs"]))
    );
    assert_eq!(index(&bench.docs), "// mine\n");
}

/// Asked for halfway, or in words this host does not know: refused before anything starts.
#[test]
fn rights_by_folder_are_understood_whole_or_refused() {
    let dir = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(dir.path().join("data"));
    let repo = dir.path().join("repo");
    let other = dir.path().join("other");
    for folder in [&repo, &other] {
        std::fs::create_dir(folder).unwrap();
    }
    let start = |fields: Value| {
        let mut params = json!({ "taskId": TASK, "repo": repo, "engine": "codex",
            "placement": "folder", "permissionMode": "auto", "consigne": "x", "attachments": [] });
        for (key, value) in fields.as_object().unwrap() {
            params[key] = value.clone();
        }
        dispatch(&host, "harness_start", params).unwrap_err()
    };
    let alone = start(json!({ "rootAttribution": 1 }));
    assert!(alone.contains("extraDirectories"), "{alone}");
    let newer = start(json!({ "rootAttribution": 2, "extraDirectories": [other] }));
    assert!(newer.contains("version 1"), "{newer}");
    let later = json!({ "taskId": TASK, "consigne": "x", "attachments": [], "rootAttribution": 1 });
    let later = dispatch(&host, "harness_send", later).unwrap_err();
    assert!(later.contains("session start"), "{later}");
    let unknown = dispatch(&host, "harness_session_roots", json!({ "taskId": TASK })).unwrap();
    assert_eq!(unknown["roots"], Value::Null);
}
