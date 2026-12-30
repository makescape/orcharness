//! `orcli policy check` and `orcli audit verify`, as an administrator runs them: no harness is
//! installed, and none is needed.
#![cfg(unix)]

#[path = "../../../shared/audit.rs"]
#[allow(dead_code)]
mod audit;
#[path = "../../../shared/org_policy.rs"]
#[allow(dead_code)]
mod org_policy;

use std::path::Path;
use std::process::{Command, Output};

fn orcli(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_orcli"))
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("ORCLI_LANG")
        .env_remove("ORCLI_HARNESS")
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn policy_check_names_the_faulty_key() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("draft.json");
    let check = |text: &str| {
        std::fs::write(&file, text).unwrap();
        orcli(dir.path(), &["policy", "check", "draft.json"])
    };
    let good = r#"{"schema": 1, "organization": "Example", "engines": ["claude", "codex"],
        "maxMode": "auto", "audit": {"retentionDays": 90}}"#;
    let out = check(good);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    for line in [
        "organization  Example",
        "engines       claude, codex",
        "maxMode       auto",
        "network       free",
        "audit         kept 90 days",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    for (wrong, key) in [
        (good.replace("engines", "engins"), "engins"),
        (good.replace("90", "7"), "audit.retentionDays"),
        (good.replace("auto", "yolo"), "maxMode"),
        (good[..40].to_owned(), "file"),
        (
            good.replace(r#""maxMode""#, r#""network": "none", "maxMode""#),
            "hostCommands",
        ),
    ] {
        let out = check(&wrong);
        assert_eq!(out.status.code(), Some(1), "{key}");
        let error = text(&out.stderr);
        assert!(error.contains(&format!("draft.json: {key}: ")), "{error}");
        assert!(out.stdout.is_empty());
    }
    let out = orcli(dir.path(), &["policy", "check", "absent.json"]);
    assert!(text(&out.stderr).contains("absent.json"));
}

/// AC-105.8: a line changed, a line taken out, a whole chain built again.
#[test]
fn verify_fails_three_times_and_names_the_file() {
    use orcharness_rpc::policy::AuditActor;
    let dir = tempfile::tempdir().unwrap();
    let fill = |data: &str, modes: [&str; 4]| {
        let folder = dir.path().join(data).join(audit::DIR);
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        let log = audit::Audit::new(folder.clone(), "digest", 365);
        for (turn, mode) in modes.iter().enumerate() {
            let entry = audit::Entry::new("turn.started").by(AuditActor::User);
            log.write(entry.turn(turn as u64 + 1).word("mode", mode))
                .unwrap();
        }
        folder
    };
    let folder = fill("data", ["plan", "auto", "auto", "auto"]);
    let lines = audit::Audit::new(folder.clone(), "digest", 365)
        .page(None, 500)
        .unwrap()
        .lines;
    let end = audit::export_end(&lines).unwrap();
    let export = format!("{}\n{end}\n", lines.join("\n"));
    std::fs::write(dir.path().join("export.jsonl"), export).unwrap();
    let verify = |data: &str| {
        let args = ["audit", "verify", "export.jsonl", "--data", data];
        orcli(dir.path(), &args)
    };
    let out = verify("data");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("4 of them are those of the export"));

    let file = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|end| end == "jsonl"))
        .unwrap();
    let whole = std::fs::read_to_string(&file).unwrap();
    let name = file.file_name().unwrap().to_str().unwrap();
    let changed = whole.replacen("\"plan\"", "\"full\"", 1);
    let removed: String = whole
        .lines()
        .enumerate()
        .filter(|(at, _)| *at != 1)
        .map(|(_, line)| format!("{line}\n"))
        .collect();
    for (what, text_now) in [("changed", changed), ("removed", removed)] {
        std::fs::write(&file, text_now).unwrap();
        let out = verify("data");
        assert_eq!(out.status.code(), Some(1), "{what}");
        assert!(text(&out.stderr).contains(name), "{}", text(&out.stderr));
    }
    // The same number of lines, every hash right: only the export tells.
    fill("rebuilt", ["full", "auto", "auto", "auto"]);
    let alone = orcli(dir.path(), &["audit", "verify", "--data", "rebuilt"]);
    assert!(alone.status.success(), "{}", text(&alone.stderr));
    assert!(text(&alone.stdout).contains("Without an export"));
    let out = verify("rebuilt");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains(name), "{}", text(&out.stderr));

    let out = verify("nowhere");
    assert!(text(&out.stderr).contains("no audit log there"));
}
