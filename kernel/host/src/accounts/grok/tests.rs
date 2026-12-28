//! A script stands for the official program: it answers as `grok` 1.0.116 does, keeps its login
//! in its `GROK_HOME`, and never sees a token of ours, for there is none.
use super::*;
use serde_json::json;
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
const FAKE: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, sys, time
home = pathlib.Path(os.environ["GROK_HOME"])
login = pathlib.Path(os.environ.get("GROK_AUTH_PATH") or home / "auth.json")
args = sys.argv[1:]
if args == ["--version"]:
    print("grok 1.0.116 (fake) [stable]")
elif args[:1] == ["login"]:
    assert args == ["login", "--device-auth"], args
    # As the program does: on its error output.
    print("\nTo sign in, open this URL in your browser:\n", file=sys.stderr, flush=True)
    print("  https://accounts.x.ai/oauth2/device?user_code=ABCD-1234\n", file=sys.stderr, flush=True)
    while not (home / "confirmed").exists():
        time.sleep(0.02)
    login.write_text('{"never": "read"}')
elif args == ["logout"]:
    login.write_text("{}")
else:
    assert args[0] == "agent" and args[-1] == "stdio", args
    signed = login.exists() and login.stat().st_size > 4
    for line in sys.stdin:
        call = json.loads(line)
        method, answer = call["method"], {}
        if method == "initialize":
            answer = {"result": {"protocolVersion": 1, "_meta": {"grokShell": True, "agentVersion": "1.0.116"}}}
        elif method == "_x.ai/auth/info":
            answer = {"result": {"methodId": "cached_token" if signed else None, "email": "someone@example.test"}}
        elif (home / "no-billing").exists():
            answer = {"error": {"code": -32000, "message": "billing unavailable"}}
        else:
            answer = {"result": {"config": {"creditUsagePercent": 61.5, "currentPeriod":
                {"start": "2026-12-13T00:00:00Z", "end": "2026-12-20T00:00:00Z"}}}}
        print(json.dumps({"jsonrpc": "2.0", "id": call["id"], **answer}), flush=True)
"#;

/// The program every test of this process runs, named by its variable.
#[cfg(unix)]
fn fake() -> bool {
    use std::sync::LazyLock;
    static PROGRAM: LazyLock<Option<tempfile::TempDir>> = LazyLock::new(|| {
        orcharness_kernel_python::find_python()?;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("grok");
        crate::executable_fixture::write(&program, FAKE, 0o755);
        std::env::set_var(grok::PROGRAM_ENV, &program);
        Some(dir)
    });
    if PROGRAM.is_none() {
        orcharness_kernel_sandbox::testing::skip("the fake Grok is a Python 3 script");
    }
    PROGRAM.is_some()
}

#[cfg(unix)]
fn home_of(at: &Path, id: &AccountId) -> PathBuf {
    let home = grok::home(&work_dir(at, id));
    storage::managed(at, id).ensure().unwrap();
    std::fs::create_dir_all(&home).unwrap();
    home
}

#[cfg(unix)]
#[test]
fn the_program_signs_each_account_in_and_out_and_says_who_it_is() {
    if !fake() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    let id = AccountId::parse(&book().create(at, "Work").unwrap().id).unwrap();
    // The tokens of an earlier version are said, then gone, and never used.
    let former = storage::managed(at, &id).directory.join("credentials.json");
    std::fs::write(&former, "{}").unwrap();
    assert_eq!(account(at, &id).error.as_deref(), Some(RECONNECT));

    let home = home_of(at, &id);
    let state = Arc::new(Login::default());
    std::thread::scope(|scope| {
        let signing = scope.spawn(|| login(at, &id, &state));
        while state.device_code().is_none() {
            assert!(!signing.is_finished(), "no code was shown");
            std::thread::sleep(Duration::from_millis(10));
        }
        let shown = state.device_code().unwrap();
        assert_eq!(shown.code, "ABCD-1234");
        assert!(shown.url.starts_with("https://accounts.x.ai/"));
        std::fs::write(home.join("confirmed"), "").unwrap();
        signing.join().unwrap().unwrap();
    });
    assert!(state.device_code().is_none() && !former.exists());

    let view = account_with_quota(at, &id);
    assert!(
        view.connected && view.live && view.error.is_none(),
        "{view:?}"
    );
    assert_eq!(view.email.as_deref(), Some("someone@example.test"));
    assert_eq!(view.windows[0].used, Some(61.5));
    assert!(signed_in_as(at, &id).is_some());
    // The limit unread, it stays connected and says why.
    std::fs::write(home.join("no-billing"), "").unwrap();
    let view = account_with_quota(at, &id);
    assert!(view.connected && view.windows.is_empty());
    assert!(view.error.unwrap().contains("billing unavailable"));

    // Another account has none of it.
    assert!(!account_with_quota(at, &AccountId::default()).connected);
    logout(at, &id).unwrap();
    let view = account(at, &id);
    assert!(!view.connected && view.error.is_none(), "{view:?}");
}

#[cfg(unix)]
#[test]
fn a_cancelled_sign_in_stops_the_program_and_signs_nobody_in() {
    if !fake() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let id = AccountId::default();
    let state = Login::default();
    std::thread::scope(|scope| {
        let signing = scope.spawn(|| login(dir.path(), &id, &state));
        while state.device_code().is_none() {
            assert!(!signing.is_finished(), "no code was shown");
            std::thread::sleep(Duration::from_millis(10));
        }
        state.cancel();
        assert!(signing.join().unwrap().unwrap_err().contains("cancelled"));
    });
    assert!(state.device_code().is_none());
    assert!(!account(dir.path(), &id).connected);
}

#[cfg(unix)]
#[test]
fn the_named_book_renames_and_removes_only_the_selected_account() {
    use crate::engines::Listing;
    if !fake() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    let book = book();
    let original = book.create(at, "Fixture").unwrap();
    let neighbor = book.create(at, "Fixture").unwrap();
    let original_id = AccountId::parse(&original.id).unwrap();
    let neighbor_id = AccountId::parse(&neighbor.id).unwrap();
    assert_ne!(original_id, neighbor_id);
    for id in [&original_id, &neighbor_id] {
        std::fs::write(home_of(at, id).join("auth.json"), "{\"never\":\"read\"}").unwrap();
    }
    let renamed = book.rename(at, &original_id, "New fixture").unwrap();
    assert_eq!(renamed.id, original.id);
    assert_eq!(renamed.created_at_ms, original.created_at_ms);
    assert!(account(at, &original_id).connected);
    book.remove(at, &original_id).unwrap();
    assert!((book.require)(at, &original_id).is_err());
    assert!(!work_dir(at, &original_id).exists());
    assert!(login(at, &original_id, &Login::default()).is_err());
    assert!(account(at, &neighbor_id).connected);
    for id in [AccountId::default(), AccountId::cli()] {
        assert!(book.remove(at, &id).is_err());
    }
    assert!(book.rename(at, &AccountId::cli(), "No").is_err());
    assert!(login(at, &AccountId::cli(), &Login::default()).is_err());
    assert!(logout(at, &AccountId::cli()).is_err());
    let listed = book.list(&Listing {
        data_dir: at,
        signing_in: &|_| false,
    });
    let listed = listed.unwrap();
    assert_eq!(listed.iter().filter(|v| !v.borrowed).count(), 2);
}

#[cfg(unix)]
#[test]
fn a_linked_account_folder_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(target.path(), dir.path().join("grok-home")).unwrap();
    let id = AccountId::default();
    assert!(account(dir.path(), &id).error.is_some());
    assert!(config(dir.path(), &id, None).is_err());
    assert_eq!(std::fs::read_dir(target.path()).unwrap().count(), 0);
}

#[test]
fn account_locks_are_stable_across_independent_file_handles() {
    let dir = tempfile::tempdir().unwrap();
    let store = storage::managed(dir.path(), &AccountId::default());
    let lock = store.lock().unwrap();
    let path = store.directory.join("credentials.lock");
    let other = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    assert!(matches!(
        other.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    drop(lock);
    other.try_lock().unwrap();
}

fn plan(start: &str, end: &str, used: serde_json::Value) -> serde_json::Value {
    json!({ "config": {
        "currentPeriod": { "type": "USAGE_PERIOD_TYPE_WEEKLY", "start": start, "end": end },
        "creditUsagePercent": used, "prepaidBalance": { "val": 12 },
    }})
}

#[test]
fn grok_plan_periods_become_windows_and_nothing_is_invented() {
    let read = |value: serde_json::Value| quota::windows(&value);
    let (start, end) = (
        "2026-12-13T17:40:17.140753+00:00",
        "2026-12-20T17:40:17.140753+00:00",
    );
    let week = read(plan(start, end, json!(3.0))).unwrap();
    assert_eq!(week.len(), 1);
    assert_eq!(week[0].limit, "seven_day");
    assert_eq!((week[0].minutes, week[0].used), (Some(10_080), Some(3.0)));
    assert_eq!(week[0].resets_at_ms, Some(1_797_788_417_140));
    // The program may give its answer without its envelope.
    assert_eq!(
        read(plan(start, end, json!(3.0))["config"].clone()).unwrap(),
        week
    );

    let month = read(plan(start, "2027-01-12T17:40:17.140753+00:00", json!(40))).unwrap();
    assert_eq!(
        (month[0].limit.as_str(), month[0].minutes),
        ("grok", Some(43_200))
    );
    // A share xAI leaves out stays unknown.
    assert_eq!(read(plan(start, end, json!(null))).unwrap()[0].used, None);
    let none = read(json!({ "config": {} })).unwrap_err();
    assert!(none.contains("no usage limit"));
    for broken in [
        plan(end, start, json!(1)),
        plan("soon", end, json!(1)),
        json!([]),
    ] {
        assert!(read(broken).is_err());
    }
}

/// The program writes its list of models with the user's umask: what matters is that nobody
/// else can write it.
#[cfg(unix)]
#[test]
fn the_windows_of_past_tasks_come_from_a_list_nobody_else_can_write() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("home");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("models_cache.json");
    let doc = json!({"models":{
        "grok-4.7":{"info":{"id":"grok-4.7", "context_window":256000}},
        "other":{"info":{"id":"wrong", "context_window":128000}},
        "zero":{"info":{"id":"zero", "context_window":0}},
        "invalid":{"info":{"id":"invalid","context_window":"large"}}
    }});
    std::fs::write(&path, doc.to_string()).unwrap();
    let mode = |path: &Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for (dir_mode, file_mode, read) in [
        (0o700, 0o664, true),
        (0o700, 0o666, false),
        (0o755, 0o644, true),
        (0o755, 0o664, false),
        (0o775, 0o644, false),
        (0o775, 0o600, true),
    ] {
        mode(&path, file_mode);
        mode(&dir, dir_mode);
        let windows = windows_of(&dir);
        assert_eq!(
            windows.len(),
            usize::from(read),
            "{dir_mode:o} {file_mode:o}"
        );
        assert!(!read || windows["grok-4.7"] == 256000);
    }
    mode(&dir, 0o700);
    let other = dir.join("other");
    std::fs::rename(&path, &other).unwrap();
    symlink(&other, &path).unwrap();
    assert!(windows_of(&dir).is_empty());
}
