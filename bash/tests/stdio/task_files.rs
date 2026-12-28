//! Real stdio RPC on closed, local-only sessions. No engine is started.

use super::*;
use std::os::unix::fs::{MetadataExt, symlink};

const LIST: &str = "harness_list_dir";
const READ: &str = "harness_read_file";
const ROOT_ERROR: &str =
    "The original Bash session folder could not be verified. Start a new session to browse files.";

fn trial() -> Trial {
    let dir = tempfile::tempdir().unwrap();
    let trial = Trial(dir.path().canonicalize().unwrap());
    let _ = dir.keep();
    fs::create_dir(trial.0.join("home")).unwrap();
    fs::create_dir(trial.project()).unwrap();
    // Have the daemon mark its own data directory first.
    let mut daemon = trial.start();
    let status = daemon.call("harness_status", Value::Null);
    if status["available"] == true {
        assert_eq!(status["taskFilesProtocol"], 1);
    }
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(8)).success());
    trial
}

fn save(trial: &Trial, id: &str, folder: &Path, origin: &Path, legacy: bool) {
    let runs = trial.data().join(id);
    fs::create_dir(&runs).unwrap();
    let mut record = json!({"taskId":id, "folder":folder, "origin":origin, "created":1});
    if folder != origin && !origin.as_os_str().is_empty() {
        record["base"] = json!("base");
    }
    if !legacy {
        let info = folder.metadata().unwrap();
        let birth = info
            .created()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        record["folderIdentity"] = json!(format!("{}:{}:{birth}", info.dev(), info.ino()));
    }
    fs::write(runs.join("session.json"), record.to_string()).unwrap();
}

fn ask(path: &str) -> Value {
    json!({"taskId":"t","path":path})
}

fn index(path: &str) -> Value {
    json!({"taskId":"t","path":path,"forIndex":true})
}

#[test]
fn task_files_only_the_active_copy_is_read_after_restart() {
    let trial = trial();
    let origin = trial.project();
    let folder = trial.0.join("active");
    fs::create_dir(&folder).unwrap();
    fs::write(origin.join("remise.py"), "origin").unwrap();
    fs::write(folder.join("remise.py"), "active").unwrap();
    save(&trial, "t", &folder, &origin, false);
    save(&trial, "old", &origin, &origin, true);
    let mut daemon = trial.start();
    assert_eq!(
        daemon.call(READ, ask("./remise.py")),
        json!({
            "path":"remise.py","content":"active","binary":false,"truncated":false
        })
    );
    assert_eq!(
        daemon.call(READ, ask(folder.join("remise.py").to_str().unwrap()))["content"],
        "active"
    );
    assert!(
        daemon.reply(READ, ask(origin.join("remise.py").to_str().unwrap()))["error"].is_string()
    );
    assert_eq!(
        daemon.reply(LIST, json!({"taskId":"old","path":""}))["error"],
        ROOT_ERROR
    );
    assert_eq!(
        daemon.reply(LIST, json!({"taskId":"other","path":""}))["error"],
        "Unknown Bash session"
    );
    assert_eq!(
        daemon.reply(READ, json!({"path":"remise.py"}))["error"],
        "Expected a Bash taskId"
    );
    fs::rename(&folder, trial.0.join("moved")).unwrap();
    assert_eq!(daemon.reply(READ, ask("remise.py"))["error"], ROOT_ERROR);
    assert!(!folder.exists());
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("remise.py"), "other").unwrap();
    assert_eq!(daemon.reply(LIST, ask(""))["error"], ROOT_ERROR);
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(8)).success());
    let mut daemon = trial.start();
    assert_eq!(daemon.reply(READ, ask("remise.py"))["error"], ROOT_ERROR);
}

#[test]
fn task_files_no_project_stays_in_its_existing_private_folder() {
    let trial = trial();
    let scratch = trial.data().join("scratch/t");
    fs::create_dir_all(&scratch).unwrap();
    fs::write(scratch.join("note"), "scratch").unwrap();
    save(&trial, "t", &scratch, Path::new(""), false);
    save(&trial, "other", &scratch, Path::new(""), false);
    let mut daemon = trial.start();
    assert_eq!(daemon.call(READ, ask("note"))["content"], "scratch");
    assert_eq!(
        daemon.reply(LIST, json!({"taskId":"other","path":""}))["error"],
        ROOT_ERROR
    );
    fs::rename(&scratch, trial.0.join("moved")).unwrap();
    assert_eq!(daemon.reply(LIST, ask(""))["error"], ROOT_ERROR);
    assert!(!scratch.exists());
}

#[test]
fn task_files_names_links_private_paths_and_index_boundaries() {
    let trial = trial();
    let folder = trial.project();
    save(&trial, "t", &folder, &folder, false);
    let child = folder.join("child");
    fs::create_dir(&child).unwrap();
    fs::write(child.join(".git"), "linked checkout").unwrap();
    fs::write(child.join("nested"), "visible by explicit choice").unwrap();
    fs::write(folder.join(".gitignore"), "ignored*\n").unwrap();
    fs::write(folder.join("ignored.txt"), "not suggested").unwrap();
    fs::write(folder.join("été clair.txt"), "deux lignes\nici").unwrap();
    for hidden in [".git", ".env", ".env.local", ".orcharness-attachments"] {
        fs::write(folder.join(hidden), "hidden").unwrap();
    }
    symlink(&child, folder.join("jump")).unwrap();
    symlink(child.join("nested"), folder.join("alias")).unwrap();
    fs::hard_link(child.join("nested"), folder.join("hard")).unwrap();
    let mut daemon = trial.start();
    let list = daemon.call(LIST, index(""));
    let entries = list["entries"].as_array().unwrap();
    assert_eq!(entries[0]["name"], "child");
    assert!(
        entries
            .iter()
            .any(|entry| entry["name"] == "ignored.txt" && entry["ignored"] == true)
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry["kind"] == "symlink" && entry["path"] == "jump")
    );
    assert!(!entries.iter().any(|entry| matches!(
        entry["name"].as_str(),
        Some(".git" | ".env" | ".env.local" | ".orcharness-attachments")
    )));
    assert_eq!(
        daemon.call(READ, ask("été clair.txt"))["content"],
        "deux lignes\nici"
    );
    assert_eq!(
        daemon.call(LIST, index("child")),
        json!({"path":"child","entries":[],"truncated":false})
    );
    assert!(daemon.reply(READ, ask("hard"))["error"].is_string());
    fs::remove_file(folder.join("hard")).unwrap();
    assert_eq!(
        daemon.call(LIST, ask("child"))["entries"][0]["name"],
        "nested"
    );
    for path in [
        "../note",
        "/outside",
        "child/../note",
        "child//nested",
        ".GIT/config",
        "jump/nested",
        "alias",
        ".env",
        ".env.local",
        ".orcharness-attachments",
        "",
    ] {
        assert!(daemon.reply(READ, ask(path))["error"].is_string(), "{path}");
    }
    assert!(daemon.reply(LIST, ask("jump"))["error"].is_string());
    assert!(daemon.reply(LIST, ask(&"x".repeat(4097)))["error"].is_string());
    assert!(
        daemon.reply(LIST, json!({"taskId":"t","path":"","forIndex":"true"}))["error"].is_string()
    );
}

#[test]
fn task_files_no_new_root_through_an_ancestor_link() {
    let trial = trial();
    let parent = trial.project();
    let folder = parent.join("descendant");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("file"), "text").unwrap();
    save(&trial, "t", &folder, &folder, false);
    let mut daemon = trial.start();
    assert_eq!(daemon.call(READ, ask("file"))["content"], "text");
    let moved = trial.0.join("moved");
    fs::rename(&parent, &moved).unwrap();
    // The target has precisely the saved identity. The path is not a
    // succession of directories any more.
    symlink(moved, parent).unwrap();
    assert_eq!(daemon.reply(READ, ask("file"))["error"], ROOT_ERROR);
    assert_eq!(daemon.reply(LIST, index(""))["error"], ROOT_ERROR);
}

#[test]
fn task_files_ignores_are_local_and_an_index_stops_at_each_checkout() {
    let trial = trial();
    let folder = trial.project();
    save(&trial, "t", &folder, &folder, false);
    let nested = folder.join("work");
    fs::create_dir_all(nested.join("deeper")).unwrap();
    fs::write(folder.join(".gitignore"), "work/*.tmp\n").unwrap();
    fs::write(nested.join(".gitignore"), "!keep.tmp\n").unwrap();
    fs::write(nested.join("keep.tmp"), "keep").unwrap();
    fs::write(nested.join("skip.tmp"), "skip").unwrap();
    fs::write(nested.join("deeper/source"), "leaf").unwrap();
    let mut daemon = trial.start();
    let list = daemon.call(LIST, index("work"));
    let entries = list["entries"].as_array().unwrap();
    assert!(
        entries
            .iter()
            .any(|e| e["name"] == "keep.tmp" && e["ignored"] == false)
    );
    assert!(
        entries
            .iter()
            .any(|e| e["name"] == "skip.tmp" && e["ignored"] == true)
    );
    let marker = nested.join(".git");
    fs::create_dir(&marker).unwrap();
    assert_eq!(
        daemon.call(LIST, index("work/deeper")),
        json!({"path":"work/deeper","entries":[],"truncated":false})
    );
    fs::remove_dir(&marker).unwrap();
    symlink("missing", marker).unwrap();
    assert_eq!(daemon.call(LIST, index("work"))["entries"], json!([]));
    assert_eq!(
        daemon.call(LIST, ask("work/deeper"))["entries"][0]["name"],
        "source"
    );
    fs::remove_file(nested.join(".gitignore")).unwrap();
    symlink(folder.join("rules"), nested.join(".gitignore")).unwrap();
    fs::write(folder.join("rules"), "!skip.tmp\n").unwrap();
    let explicit = daemon.call(LIST, ask("work"));
    let entries = explicit["entries"].as_array().unwrap();
    assert!(
        entries
            .iter()
            .any(|e| e["name"] == "skip.tmp" && e["ignored"] == true)
    );
}

#[test]
fn task_files_preview_and_listing_caps() {
    let trial = trial();
    let folder = trial.project();
    save(&trial, "t", &folder, &folder, false);
    fs::write(folder.join("binary"), b"binary\0text").unwrap();
    fs::write(folder.join("exact"), vec![b'a'; 1 << 20]).unwrap();
    let mut bytes = vec![b'b'; (1 << 20) + 1];
    bytes[3] = b'\n';
    fs::write(folder.join("large"), bytes).unwrap();
    fs::create_dir(folder.join("many")).unwrap();
    for n in 0..2003 {
        fs::write(folder.join(format!("many/{n}")), []).unwrap();
    }
    let mut daemon = trial.start();
    let binary = daemon.call(READ, ask("binary"));
    assert_eq!(binary["binary"], true);
    assert_eq!(binary["content"], "");
    let exact = daemon.call(READ, ask("exact"));
    assert_eq!(exact["truncated"], false);
    assert_eq!(exact["content"].as_str().unwrap().len(), 1 << 20);
    let large = daemon.call(READ, ask("large"));
    assert_eq!(large["truncated"], true);
    assert_eq!(large["content"], "bbb");
    let list = daemon.call(LIST, ask("many"));
    assert_eq!(list["truncated"], true);
    assert_eq!(list["entries"].as_array().unwrap().len(), 2000);
    assert_eq!(
        daemon.call(LIST, index("many")),
        json!({"path":"many","entries":[],"truncated":true})
    );
}
