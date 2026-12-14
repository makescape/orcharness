use super::*;
use chrono::TimeDelta;
use reqwest::Url;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
#[test]
fn grok_catalog_accepts_cli_modes_unless_others_can_write_it() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".grok");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.join("models_cache.json");
    let model = "grok-4.7-build-fast";
    let doc = json!({"models":{(model):{"info":{
        "id":model, "context_window":256000, "context_windows":[256000,500000],
        "supports_reasoning_effort":true, "reasoning_efforts":[{"value":"high","default":true}]
    }}}});
    std::fs::write(&path, doc.to_string()).unwrap();
    for mode in [0o664, 0o644] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let models = catalog::cached_options(home.path()).expect("read the CLI model catalog");
        assert_eq!(models[model].window, 256000);
        assert_eq!(models[model].default_effort.as_deref(), Some("high"));
        assert!(storage::read_private(&path).is_err());
    }

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(catalog::cached_options(home.path()).is_none());
    // Outside a private directory, readable by others is fine and writable is not.
    for (dir_mode, file_mode, read) in [
        (0o755, 0o644, true),
        (0o755, 0o600, true),
        (0o750, 0o640, true),
        (0o755, 0o664, false),
        (0o755, 0o646, false),
        (0o775, 0o644, false),
        (0o757, 0o644, false),
        (0o775, 0o600, true),
    ] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(file_mode)).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(dir_mode)).unwrap();
        let models = catalog::cached_options(home.path());
        assert_eq!(models.is_some(), read, "{dir_mode:o} {file_mode:o}");
        if let Some(models) = models {
            assert_eq!(models[model].efforts, ["high"]);
            assert_eq!(models[model].windows, [256000, 500000]);
        }
    }
    // Credentials still require a private file.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(storage::read_private(&path).is_err());
    let other = dir.join("other");
    std::fs::hard_link(&path, &other).unwrap();
    assert!(catalog::cached_options(home.path()).is_none());
    std::fs::remove_file(&path).unwrap();
    symlink(&other, &path).unwrap();
    assert!(catalog::cached_options(home.path()).is_none());
}

#[test]
fn grok_windows_use_only_matching_model_defaults_from_the_private_catalog() {
    let home = tempfile::tempdir().unwrap();
    assert!(catalog::cached_options(home.path()).is_none());
    let dir = home.path().join(".grok");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("models_cache.json");
    let doc = json!({"models":{
        "grok-4.7-build-fast":{"info":{"id":"grok-4.7-build-fast",
            "context_window":256000, "context_windows":[500000,0,256000,500000],
            "supports_reasoning_effort":true,
            "reasoning_efforts":[{"value":"xhigh"},{"value":"high","default":true},
               {"value":"low"},{"value":"low"},{"value":"private-field"},{"value":"medium"}]},
            "ignored":"fixture"},
        "grok-4.7":{"info":{"id":"grok-4.7", "context_window":500000}},
        "other":{"info":{"id":"wrong", "context_window":128000}},
        "zero":{"info":{"id":"zero", "context_window":0}},
        "no_default":{"info":{"id":"no_default", "context_windows":[256000,500000]}},
        "conflict":{"info":{"id":"conflict","context_window":200000,"context_windows":[256000]}},
        "invalid":{"info":{"id":"invalid","context_window":"large"}}
    }});
    std::fs::write(&path, doc.to_string()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let models = catalog::cached_options(home.path()).unwrap();
    assert_eq!(models.len(), 2);
    let fast = &models["grok-4.7-build-fast"];
    assert_eq!(fast.window, 256000);
    assert_eq!(fast.windows, [256000, 500000]);
    assert_eq!(fast.efforts, ["low", "medium", "high", "xhigh"]);
    assert_eq!(fast.default_effort.as_deref(), Some("high"));
    assert_eq!(models["grok-4.7"].window, 500000);
    assert!(models["grok-4.7"].windows.is_empty());
    assert!(models["grok-4.7"].efforts.is_empty());
    std::fs::write(&path, b"{").unwrap();
    assert!(catalog::cached_options(home.path()).is_none());
}

const ACCESS: &str = "fixture.access.first";
const ROTATED: &str = "fixture.access.rotated";
const REFRESH: &str = "fixture.refresh.first";
const NEW_REFRESH: &str = "fixture.refresh.rotated";
const PRIVATE_ERROR: &str = "fixture.private.error";

struct Stub {
    listener: TcpListener,
    origin: String,
}

impl Stub {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        Self { listener, origin }
    }

    fn client(&self) -> oidc::Client {
        oidc::Client::new(Url::parse(&self.origin).unwrap()).unwrap()
    }

    fn accept(&self) -> Request {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => return Request::read(stream),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => panic!("test OAuth listener failed"),
            }
            assert!(
                Instant::now() < deadline,
                "timed out listening for fixture request"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn discovery(&self) {
        let request = self.accept();
        assert_eq!(
            request.line,
            "GET /.well-known/openid-configuration HTTP/1.1"
        );
        request.reply(
            200,
            json!({
                "issuer": self.origin,
                "token_endpoint": format!("{}/oauth2/token", self.origin),
            }),
        );
    }

    fn device(&self, page: &str) {
        let request = self.accept();
        assert_eq!(request.line, "POST /oauth2/device/code HTTP/1.1");
        assert!(request.form.contains("client_id"));
        assert!(request.form.contains("grok-cli%3Aaccess"));
        request.reply(
            200,
            json!({
                "device_code": "fixture.device.code",
                "user_code": "TEST-123",
                "verification_uri": page,
                "expires_in": 45,
                "interval": 1,
            }),
        );
    }
}

struct Request {
    stream: TcpStream,
    line: String,
    form: String,
}

impl Request {
    fn read(mut stream: TcpStream) -> Self {
        // macOS hands the listener's non-blocking mode to what it accepts.
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut length = 0;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            if header.is_empty() || header == "\r\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).unwrap();
        Self {
            stream,
            line: line.trim_end().into(),
            form: String::from_utf8(bytes).unwrap(),
        }
    }

    fn reply(mut self, code: u16, json: serde_json::Value) {
        let body = json.to_string();
        write!(self.stream, "HTTP/1.1 {code} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    }
}

fn grant(access: &str, refresh: &str) -> serde_json::Value {
    json!({
        "access_token": access,
        "refresh_token": refresh,
        "expires_in": 10_000,
        "token_type": "Bearer",
    })
}

#[test]
fn managed_device_login_refresh_and_quarantine_use_one_grant_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let created = book().create(dir.path(), "Fixture named").unwrap();
    let account_id = AccountId::parse(&created.id).unwrap();
    let (login, _) = Login::new();
    let stub = Stub::new();
    let client = stub.client();
    let server = thread::spawn(move || {
        stub.discovery();
        stub.device("https://accounts.x.ai/device");
        let poll = stub.accept();
        assert_eq!(poll.line, "POST /oauth2/token HTTP/1.1");
        assert!(poll.form.contains("device_code=fixture.device.code"));
        poll.reply(400, json!({ "error": "authorization_pending" }));
        stub.accept().reply(200, grant(ACCESS, REFRESH));

        stub.discovery();
        let refresh = stub.accept();
        assert!(
            refresh.form.contains("grant_type=refresh_token") && refresh.form.contains(REFRESH)
        );
        refresh.reply(200, grant(ROTATED, NEW_REFRESH));

        stub.discovery();
        let refresh = stub.accept();
        assert!(refresh.form.contains(NEW_REFRESH) && !refresh.form.contains(REFRESH));
        refresh.reply(
            400,
            json!({"error":"invalid_grant","error_description":PRIVATE_ERROR}),
        );
    });

    assert!(!account(dir.path(), &account_id).connected);
    assert!(account(dir.path(), &AccountId::default()).error.is_none());
    sign_in(dir.path(), &account_id, &login, &client).unwrap();
    assert!(login.device_code().is_none());
    let first = access(dir.path(), &account_id, None).unwrap();
    assert!(first.expose() == ACCESS);
    let managed = |rejected| {
        managed_access(dir.path(), &account_id, Some(rejected), |token| {
            client.refresh(token)
        })
    };
    let rotated = managed(&first).unwrap();
    assert!(rotated.expose() == ROTATED);
    let current = managed_access(dir.path(), &account_id, Some(&first), |_| {
        panic!("a replaced access token cannot spend the current refresh token")
    })
    .unwrap();
    assert!(current == rotated);
    let error = managed(&rotated).unwrap_err();
    assert_eq!(error, SIGN_IN);
    assert!(!error.contains(PRIVATE_ERROR));
    assert_eq!(
        managed_access(dir.path(), &account_id, Some(&rotated), |_| panic!(
            "a quarantined grant cannot be refreshed"
        ))
        .unwrap_err(),
        SIGN_IN,
    );
    server.join().unwrap();

    let view = account(dir.path(), &account_id);
    assert!(!view.connected && !view.borrowed);
    assert!(view.email.is_none() && view.organization.is_none());
    let account_dir = dir.path().join("grok-home").join(&created.id);
    let stored = std::fs::read_to_string(account_dir.join("credentials.json")).unwrap();
    assert!(![ACCESS, ROTATED, REFRESH, NEW_REFRESH, PRIVATE_ERROR]
        .iter()
        .any(|value| stored.contains(value)));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&account_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(account_dir.join("credentials.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    logout(dir.path(), &account_id).unwrap();
    assert!(!account_dir.join("credentials.json").exists());
    assert!(account_dir.join("credentials.lock").exists());
}

#[test]
fn cancelled_device_login_clears_the_ui_and_does_not_save_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let id = AccountId::default();
    let (login, _) = Login::new();
    let login = Arc::new(login);
    let stub = Stub::new();
    let client = stub.client();
    let cancelling = Arc::clone(&login);
    let server = thread::spawn(move || {
        stub.discovery();
        stub.device("https://accounts.x.ai/device");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(code) = cancelling.device_code() {
                assert_eq!(code.url, "https://accounts.x.ai/device");
                assert_eq!(code.code, "TEST-123");
                cancelling.cancel();
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    });
    let started = Instant::now();
    assert_eq!(
        sign_in(dir.path(), &id, &login, &client).unwrap_err(),
        CANCELLED
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(login.device_code().is_none());
    assert!(!account(dir.path(), &id).connected);
    server.join().unwrap();
}

#[test]
fn discovery_rejects_another_origin_and_filters_a_server_error() {
    let stub = Stub::new();
    let client = stub.client();
    let server = thread::spawn(move || {
        stub.accept().reply(
            200,
            json!({
                "issuer": stub.origin,
                "token_endpoint": format!("https://example.test/{PRIVATE_ERROR}"),
            }),
        );
        stub.discovery();
        stub.accept()
            .reply(503, json!({"error_description":PRIVATE_ERROR}));
    });
    let error = |failure| match failure {
        oidc::Failure::Other(error) => error,
        oidc::Failure::InvalidGrant => panic!("unexpected grant failure"),
    };
    let token = SecretValue::new(REFRESH.into());
    let first = match client.refresh(&token) {
        Err(failure) => error(failure),
        Ok(_) => panic!("an untrusted endpoint was accepted"),
    };
    assert!(first.contains("unexpected token host") && !first.contains(PRIVATE_ERROR));
    let second = match client.refresh(&token) {
        Err(failure) => error(failure),
        Ok(_) => panic!("server error was accepted"),
    };
    assert!(second.contains("HTTP 503") && !second.contains(PRIVATE_ERROR));
    server.join().unwrap();
}

#[test]
fn an_untrusted_device_verification_page_is_not_published() {
    let stub = Stub::new();
    let client = stub.client();
    let server = thread::spawn(move || {
        stub.discovery();
        stub.device("https://accounts.x.ai.example.test/device");
    });
    let (login, _) = Login::new();
    match client.device_login(&login) {
        Err(error) => assert!(error.contains("unexpected device verification address")),
        Ok(_) => panic!("an untrusted page was accepted"),
    }
    assert!(login.device_code().is_none());
    server.join().unwrap();
}

#[test]
fn the_cli_reader_selects_only_the_expected_oidc_grant() {
    let home = tempfile::tempdir().unwrap();
    let grok = home.path().join(".grok");
    std::fs::create_dir(&grok).unwrap();
    let file = grok.join("auth.json");
    let expires = Utc::now() + TimeDelta::hours(2);
    let entry = format!("{}::{}", oidc::ISSUER, oidc::CLIENT_ID);
    let write =
        |key| {
            let mut out = orcharness_kernel_platform::private_file(
                std::fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .create(true),
            )
            .open(&file)
            .unwrap();
            serde_json::to_writer(&mut out, &json!({
            "another-entry": {"key":"fixture-paid-key","email":PRIVATE_ERROR},
            (entry.as_str()): {
                "auth_mode":"oidc", "key":key, "create_time":Utc::now(), "expires_at":expires,
                "oidc_client_id":oidc::CLIENT_ID,"oidc_issuer":oidc::ISSUER,
                "refresh_token":REFRESH,"email":PRIVATE_ERROR
            }
        })).unwrap();
        };
    write(ACCESS);
    let (chosen, until) = storage::read_cli(home.path()).unwrap().unwrap();
    assert!(chosen.expose() == ACCESS && until == expires);
    let debug = format!("{chosen:?}");
    assert!(![ACCESS, REFRESH, PRIVATE_ERROR]
        .iter()
        .any(|value| debug.contains(value)));
    write("xai-fixture-paid-key");
    assert!(storage::read_cli(home.path()).unwrap().is_none());
    let (login_state, _) = Login::new();
    assert!(login(home.path(), &AccountId::cli(), &login_state).is_err());
    assert!(logout(home.path(), &AccountId::cli()).is_err());
}

#[cfg(unix)]
#[test]
fn a_linked_credential_file_and_linked_managed_directory_are_refused() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let fake_home = dir.path().join(".grok");
    std::fs::create_dir(&fake_home).unwrap();
    let unrelated = target.path().join("fixture");
    std::fs::write(&unrelated, PRIVATE_ERROR).unwrap();
    symlink(&unrelated, fake_home.join("auth.json")).unwrap();
    assert!(storage::read_cli(dir.path()).is_err());
    symlink(target.path(), dir.path().join("grok-home")).unwrap();
    let id = AccountId::default();
    assert!(account(dir.path(), &id).error.is_some());
    assert!(logout(dir.path(), &id).is_err());
    assert_eq!(std::fs::read_to_string(unrelated).unwrap(), PRIVATE_ERROR);
}

#[test]
fn the_token_endpoint_does_not_follow_redirects() {
    let stub = Stub::new();
    let client = stub.client();
    let destination = Stub::new();
    let url = format!("{}/capture", destination.origin);
    let server = thread::spawn(move || {
        stub.discovery();
        let mut request = stub.accept();
        assert!(request.form.contains(REFRESH));
        write!(request.stream, "HTTP/1.1 302 Found\r\nLocation: {url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let result = client.refresh(&SecretValue::new(REFRESH.into()));
    match result {
        Err(oidc::Failure::Other(error)) => assert!(error.contains("HTTP 302")),
        _ => panic!("a redirect was accepted"),
    }
    assert!(
        matches!(destination.listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
    server.join().unwrap();
}

#[test]
fn account_locks_are_stable_across_independent_file_handles() {
    let dir = tempfile::tempdir().unwrap();
    let id = AccountId::default();
    let store = storage::managed(dir.path(), &id);
    let lock = store.lock(None).unwrap();
    let path = dir
        .path()
        .join("grok-home")
        .join(id.as_str())
        .join("credentials.lock");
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

#[test]
fn the_named_book_renames_and_removes_only_the_selected_account() {
    use crate::engines::Listing;

    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    let book = book();
    let original = book.create(at, "Fixture").unwrap();
    let neighbor = book.create(at, "Fixture").unwrap();
    let original_id = AccountId::parse(&original.id).unwrap();
    let neighbor_id = AccountId::parse(&neighbor.id).unwrap();
    assert_ne!(original_id, neighbor_id);
    for (id, value) in [(&original_id, ACCESS), (&neighbor_id, ROTATED)] {
        let store = storage::managed(at, id);
        let _held = store.lock_existing().unwrap().unwrap();
        let now = Utc::now();
        store
            .save(&Stored::Credentials(Credentials {
                access: SecretValue::new(value.into()),
                refresh: SecretValue::new(REFRESH.into()),
                issued: now,
                expires: now + TimeDelta::hours(2),
            }))
            .unwrap();
    }
    let renamed = book.rename(at, &original_id, "New fixture").unwrap();
    assert_eq!(renamed.id, original.id);
    assert_eq!(renamed.created_at_ms, original.created_at_ms);
    assert!(access(at, &original_id, None).unwrap().expose() == ACCESS);
    book.remove(at, &original_id).unwrap();
    assert!((book.require)(at, &original_id).is_err());
    assert!(access(at, &original_id, None).is_err());
    let (login_state, _) = Login::new();
    assert!(login(at, &original_id, &login_state).is_err());
    assert!(access(at, &neighbor_id, None).unwrap().expose() == ROTATED);
    assert!(book.remove(at, &AccountId::default()).is_err());
    assert!(book.remove(at, &AccountId::cli()).is_err());
    assert!(book.rename(at, &AccountId::cli(), "No").is_err());
    assert!(account(at, &AccountId::default()).error.is_none());
    let listed = book
        .list(&Listing {
            data_dir: at,
            signing_in: &|_| false,
        })
        .unwrap();
    let owned: Vec<_> = listed.iter().filter(|v| !v.borrowed).collect();
    assert_eq!(owned.len(), 2);
    assert_eq!(owned[0].id, AccountId::default().as_str());
    assert_eq!(owned[1], &neighbor);
    assert!(listed.iter().skip(1).all(|item| !item.borrowed));
    assert!(at
        .join("grok-home")
        .join(&original.id)
        .join("credentials.lock")
        .exists());
    assert!(!at
        .join("grok-home")
        .join(&original.id)
        .join("credentials.json")
        .exists());
}

fn plan(start: &str, end: &str, used: serde_json::Value) -> serde_json::Value {
    json!({ "config": {
        "currentPeriod": { "type": "USAGE_PERIOD_TYPE_WEEKLY", "start": start, "end": end },
        "creditUsagePercent": used, "prepaidBalance": { "val": 12 },
        "topUpMethod": PRIVATE_ERROR,
    }})
}

#[test]
fn grok_plan_periods_become_windows_and_nothing_is_invented() {
    let read = |value: serde_json::Value| quota::windows(value.to_string().as_bytes());
    let (start, end) = (
        "2026-12-13T17:40:17.140753+00:00",
        "2026-12-20T17:40:17.140753+00:00",
    );
    let week = read(plan(start, end, json!(3.0))).unwrap();
    assert_eq!(week.len(), 1);
    assert_eq!(week[0].limit, "seven_day");
    assert_eq!((week[0].minutes, week[0].used), (Some(10_080), Some(3.0)));
    assert_eq!(week[0].resets_at_ms, Some(1_797_788_417_140));

    let month = read(plan(start, "2027-01-12T17:40:17.140753+00:00", json!(40))).unwrap();
    assert_eq!(
        (month[0].limit.as_str(), month[0].minutes),
        ("grok", Some(43_200))
    );
    // A share xAI leaves out stays unknown.
    assert_eq!(read(plan(start, end, json!(null))).unwrap()[0].used, None);
    assert!(read(json!({ "config": {} }))
        .unwrap_err()
        .contains("no usage limit"));
    for broken in [
        plan(end, start, json!(1)),
        plan("soon", end, json!(1)),
        json!([]),
    ] {
        assert!(read(broken).is_err());
    }
}

/// A connected named account of `dir`, whose token is far from its expiry.
fn connected(dir: &std::path::Path) -> AccountId {
    let created = book().create(dir, "Fixture quota").unwrap();
    let id = AccountId::parse(&created.id).unwrap();
    let store = storage::managed(dir, &id);
    let _held = store.lock(None).unwrap();
    let now = Utc::now();
    store
        .save(&Stored::Credentials(Credentials {
            access: SecretValue::new(ACCESS.into()),
            refresh: SecretValue::new(REFRESH.into()),
            issued: now,
            expires: now + TimeDelta::days(1),
        }))
        .unwrap();
    id
}

#[test]
fn a_grok_account_shows_its_plan_limit_or_why_not_and_stays_connected() {
    let dir = tempfile::tempdir().unwrap();
    let id = connected(dir.path());
    let stub = Stub::new();
    let origin = stub.origin.clone();
    let server = thread::spawn(move || {
        let request = stub.accept();
        assert_eq!(request.line, "GET /v1/billing?format=credits HTTP/1.1");
        request.reply(
            200,
            plan("2026-12-13T00:00:00Z", "2026-12-20T00:00:00Z", json!(61.5)),
        );
        stub.accept().reply(503, json!({ "error": PRIVATE_ERROR }));
        stub.accept().reply(200, json!({ "config": PRIVATE_ERROR }));
    });
    let read = || quota_view(dir.path(), &id, proxy::Client::new(&origin));

    let view = read();
    assert!(view.connected && view.live && view.error.is_none());
    assert!(view.observed_at_ms.is_some());
    assert_eq!(view.windows[0].used, Some(61.5));
    let sent = serde_json::to_string(&view).unwrap();
    assert!(![ACCESS, REFRESH, PRIVATE_ERROR, "prepaid"]
        .iter()
        .any(|secret| sent.contains(secret)));

    for expected in ["HTTP 503", "unreadable"] {
        let view = read();
        assert!(view.connected && view.windows.is_empty() && !view.live);
        let error = view.error.unwrap();
        assert!(
            error.contains(expected) && !error.contains(PRIVATE_ERROR),
            "{error}"
        );
    }
    server.join().unwrap();
    // Nobody answers any more: still connected, with the reason.
    let view = read();
    assert!(view.connected && view.error.unwrap().contains("Cannot reach xAI"));
}

#[test]
fn a_signed_out_grok_account_asks_nothing_of_xai() {
    let dir = tempfile::tempdir().unwrap();
    let client =
        || -> Result<proxy::Client, proxy::Failure> { proxy::Client::new("http://127.0.0.1:9") };
    let view = quota_view(dir.path(), &AccountId::default(), client());
    assert!(!view.connected && view.error.is_none() && view.windows.is_empty());
}

fn offered(ids: &[&str]) -> serde_json::Value {
    let models: Vec<_> = ids
        .iter()
        .map(|id| {
            json!({ "id": id, "owned_by": PRIVATE_ERROR, "context_window": 256000,
                "context_windows": [256000, 500000], "supports_reasoning_effort": true,
                "reasoning_effort": "high", "reasoning_efforts": [{ "value": "high" }, { "value": "low" }] })
        })
        .collect();
    json!({ "object": "list", "data": models })
}

#[test]
fn without_the_cli_the_catalog_is_asked_of_xai_once_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    let id = connected(dir.path());
    let wanted = ["grok-4.7", "grok-4.6"];
    let stub = Stub::new();
    let origin = stub.origin.clone();
    let server = thread::spawn(move || {
        let request = stub.accept();
        assert_eq!(request.line, "GET /v1/models HTTP/1.1");
        request.reply(200, offered(&["grok-4.7", "grok-4.6"]));
    });
    let ask = || {
        catalog::options(dir.path(), &id, &wanted, Default::default(), || {
            proxy::Client::new(&origin)
        })
    };
    let options = ask().unwrap();
    server.join().unwrap();
    assert_eq!(options["grok-4.7"].windows, [256000, 500000]);
    assert_eq!(options["grok-4.6"].efforts, ["low", "high"]);
    assert_eq!(options["grok-4.6"].default_effort.as_deref(), Some("high"));

    // Nobody listens any more: the answer kept on disk is enough, and holds nothing else.
    assert_eq!(ask().unwrap(), options);
    let path = storage::root(dir.path()).join("models.json");
    let mut kept: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let text = kept.to_string();
    assert!(![ACCESS, REFRESH, PRIVATE_ERROR]
        .iter()
        .any(|s| text.contains(s)));
    assert_eq!(catalog::model_windows(dir.path())["grok-4.7"], 256000);

    // Past a day it is asked again, and still serves when xAI does not answer.
    kept["read_at_ms"] = json!(1);
    storage::write_private(&path, &kept).unwrap();
    assert_eq!(ask().unwrap(), options);
    // The file beside the accounts is not one of them.
    let listed = book()
        .list(&crate::engines::Listing {
            data_dir: dir.path(),
            signing_in: &|_| false,
        })
        .unwrap();
    assert!(!listed.iter().any(|a| a.id.contains("models")));
}

#[test]
fn a_complete_cli_catalog_asks_nothing_and_an_unreachable_one_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let id = connected(dir.path());
    let cli = || catalog::listed(offered(&["grok-4.7"]).to_string().as_bytes()).unwrap();
    let read = catalog::options(dir.path(), &id, &["grok-4.7"], cli(), || {
        panic!("the CLI's catalog is enough")
    });
    assert_eq!(read.unwrap(), cli());

    let nobody = || proxy::Client::new("http://127.0.0.1:9");
    let none = catalog::options(dir.path(), &id, &["grok-4.7"], Default::default(), nobody);
    assert!(none.unwrap_err().contains("Cannot reach xAI"));
    // What the CLI knows still serves when a newer model is missing from it.
    let partial = catalog::options(dir.path(), &id, &["grok-4.7", "grok-9"], cli(), nobody);
    assert_eq!(partial.unwrap(), cli());

    // The route is gone but xAI answers: the models stay usable without their settings.
    let stub = Stub::new();
    let origin = stub.origin.clone();
    let server = thread::spawn(move || {
        stub.accept().reply(404, json!({ "error": PRIVATE_ERROR }));
    });
    let gone = catalog::options(dir.path(), &id, &["grok-4.7"], Default::default(), || {
        proxy::Client::new(&origin)
    });
    server.join().unwrap();
    assert!(gone.unwrap().is_empty());
    assert!(catalog::listed(b"{").is_none());
    assert!(catalog::listed(br#"{"data":[{"id":"x"}]}"#).is_none());
}
