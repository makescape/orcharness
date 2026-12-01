use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A local HTTP server answering `routes` (path → status, body, delay), as many times as asked.
fn serve(routes: Vec<(&'static str, u16, &'static str, Duration)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let routes = routes.clone();
            std::thread::spawn(move || {
                let mut line = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                reader.read_line(&mut line).unwrap();
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                }
                let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                let (status, body, delay) = routes
                    .iter()
                    .find(|(route, ..)| *route == path)
                    .map(|(_, status, body, delay)| (*status, *body, *delay))
                    .unwrap_or((404, "absent", Duration::ZERO));
                std::thread::sleep(delay);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    address
}

fn endpoints(base: &str) -> Endpoints {
    Endpoints {
        npm: base.into(),
        claude: format!("{base}/claude"),
        opencode: format!("{base}/opencode"),
    }
}

struct NoProbe;

impl Probe for NoProbe {
    fn exists(&self, _: &Path) -> bool {
        false
    }
    fn read_small(&self, _: &Path, _: u64) -> Option<String> {
        None
    }
    fn real_path(&self, _: &Path) -> Option<PathBuf> {
        None
    }
    fn find(&self, _: &str) -> Option<PathBuf> {
        None
    }
    fn output(&self, program: &Path, args: &[&str]) -> Option<String> {
        (program == Path::new("/opt/homebrew/bin/brew")
            && args == ["info", "--json=v2", "opencode"])
        .then(|| r#"{"formulae":[{"versions":{"stable":"2.2.6"}}],"casks":[]}"#.to_owned())
    }
}

#[test]
fn each_source_is_read_from_its_place() {
    let base = serve(vec![
        (
            "/@openai%2Fcodex/latest",
            200,
            r#"{"name":"@openai/codex","version":"0.167.0"}"#,
            Duration::ZERO,
        ),
        ("/claude/stable", 200, "2.1.311\n", Duration::ZERO),
        (
            "/opencode",
            200,
            r#"{"channel":"latest","version":"2.2.6"}"#,
            Duration::ZERO,
        ),
        (
            "/claude/latest",
            200,
            "<html>pas une version</html>",
            Duration::ZERO,
        ),
        ("/opencode-ai/latest", 500, "{}", Duration::ZERO),
    ]);
    let at = endpoints(&base);
    let read = |source| fetch(&source, &at, &NoProbe);
    assert_eq!(
        read(Source::Npm("@openai/codex".into())).as_deref(),
        Some("0.167.0")
    );
    assert_eq!(read(Source::Claude("stable")).as_deref(), Some("2.1.311"));
    assert_eq!(read(Source::OpenCode).as_deref(), Some("2.2.6"));
    // Not a version, a refusal, nobody: none.
    assert_eq!(read(Source::Claude("latest")), None);
    assert_eq!(read(Source::Npm("opencode-ai".into())), None);
    assert_eq!(read(Source::Npm("absent".into())), None);
    let brew = Source::Brew {
        brew: "/opt/homebrew/bin/brew".into(),
        name: "opencode".into(),
        cask: false,
    };
    assert_eq!(read(brew).as_deref(), Some("2.2.6"));
}

#[test]
fn a_slow_server_is_given_up_within_the_timeout() {
    let base = serve(vec![(
        "/slow/latest",
        200,
        r#"{"version":"1.0.0"}"#,
        Duration::from_secs(8),
    )]);
    let started = Instant::now();
    assert_eq!(
        fetch(&Source::Npm("slow".into()), &endpoints(&base), &NoProbe),
        None
    );
    assert!(
        started.elapsed() < Duration::from_secs(7),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn only_a_plain_version_is_accepted() {
    assert_eq!(valid(" 2.1.319\n").as_deref(), Some("2.1.319"));
    for refused in ["2.1", "2.1.319-beta", "v2.1.3", "latest", "1.2.3.4", ""] {
        assert_eq!(valid(refused), None, "{refused}");
    }
    assert_eq!(semver("codex-cli 0.164.0"), Some((0, 164, 0)));
    assert_eq!(semver("2.1.319 (Claude Code)"), Some((2, 1, 319)));
    assert_eq!(semver("v1.19.5-beta"), Some((1, 19, 5)));
    assert_eq!(semver("aucune"), None);
}

#[test]
fn the_advisory_compares_numbers_not_text() {
    assert_eq!(
        advisory(Some("0.164.0"), Some("0.167.0")),
        Advisory::BehindLatest
    );
    assert_eq!(advisory(Some("2.10.0"), Some("2.9.9")), Advisory::Current);
    assert_eq!(
        advisory(Some("codex-cli 0.167.0"), Some("0.167.0")),
        Advisory::Current
    );
    assert_eq!(advisory(None, Some("1.0.0")), Advisory::Unknown);
    assert_eq!(advisory(Some("1.0.0"), None), Advisory::Unknown);
    assert_eq!(
        serde_json::to_value(Advisory::BehindLatest).unwrap(),
        "behind_latest"
    );
}

#[test]
fn brew_info_gives_the_formula_or_the_cask() {
    let formula = r#"{"formulae":[{"name":"opencode","versions":{"stable":"2.2.6","head":null}}],"casks":[]}"#;
    assert_eq!(brew_latest(formula, false).as_deref(), Some("2.2.6"));
    let cask = r#"{"formulae":[],"casks":[{"token":"codex","version":"0.167.0,abc"}]}"#;
    assert_eq!(brew_latest(cask, true).as_deref(), Some("0.167.0"));
    assert_eq!(
        brew_latest(r#"{"casks":[{"version":"latest"}]}"#, true),
        None
    );
    assert_eq!(brew_latest("pas du json", false), None);
}

#[test]
fn the_claude_channel_is_the_last_one_said() {
    let dir = tempfile::tempdir().unwrap();
    let (config, managed) = (dir.path().join("claude"), dir.path().join("managed"));
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(managed.join("managed-settings.d")).unwrap();
    assert_eq!(
        claude_channel(&claude_settings(&config, &managed)),
        "latest"
    );
    std::fs::write(
        config.join("settings.json"),
        r#"{"autoUpdatesChannel":"stable"}"#,
    )
    .unwrap();
    assert_eq!(
        claude_channel(&claude_settings(&config, &managed)),
        "stable"
    );
    // The machine's managed settings come after the user's, their drop-ins in name order.
    let drops = managed.join("managed-settings.d");
    std::fs::write(
        drops.join("20-b.json"),
        r#"{"autoUpdatesChannel":"latest"}"#,
    )
    .unwrap();
    std::fs::write(
        drops.join("10-a.json"),
        r#"{"autoUpdatesChannel":"stable"}"#,
    )
    .unwrap();
    std::fs::write(
        drops.join(".30-hidden.json"),
        r#"{"autoUpdatesChannel":"stable"}"#,
    )
    .unwrap();
    std::fs::write(
        drops.join("40-bad.json"),
        r#"{"autoUpdatesChannel":"nightly"}"#,
    )
    .unwrap();
    assert_eq!(
        claude_channel(&claude_settings(&config, &managed)),
        "latest"
    );
}

#[test]
fn each_owner_reads_its_own_channel() {
    use crate::maintenance::products;
    let claude = Owner::Native {
        installer: "claude",
        path: "/c".into(),
        native: NativeInstaller::Claude,
        executable: "/c".into(),
        codex_home: None,
    };
    assert_eq!(
        sources(&claude, &products::of("claude"), || "stable"),
        [Source::Claude("stable")]
    );
    let opencode = Owner::Native {
        installer: "opencode",
        path: "/o".into(),
        native: NativeInstaller::OpenCode,
        executable: "/o".into(),
        codex_home: None,
    };
    assert_eq!(
        sources(&opencode, &products::of("opencode"), || unreachable!()),
        [Source::OpenCode, Source::Npm("@opencode/cli".into())]
    );
    let npm = Owner::Npm {
        prefix: "/usr/local".into(),
        package: "opencode-ai".into(),
        npm: None,
    };
    assert_eq!(
        sources(&npm, &products::of("opencode"), || unreachable!()),
        [Source::Npm("opencode-ai".into())]
    );
    let termorcharness = Owner::Termorcharness {
        path: "/d/runtime/codex".into(),
    };
    assert!(sources(&termorcharness, &products::of("codex"), || unreachable!()).is_empty());
}

/// One lookup per source at a time, kept an hour; the caller never waits past its budget.
#[test]
fn a_version_is_read_once_and_never_waited_for_too_long() {
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    let latest = Latest::new(Arc::new(move |source| {
        counted.fetch_add(1, Ordering::SeqCst);
        match source {
            Source::Npm(name) if name == "lent" => {
                std::thread::sleep(Duration::from_millis(400));
                Some("3.0.0".into())
            }
            Source::Npm(name) if name == "vite" => Some("1.2.3".into()),
            _ => None,
        }
    }));
    let fast = [Source::Npm("vite".into())];
    assert_eq!(
        latest.of(&fast, Duration::from_secs(2)).as_deref(),
        Some("1.2.3")
    );
    assert_eq!(
        latest.of(&fast, Duration::from_secs(2)).as_deref(),
        Some("1.2.3")
    );
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    // Too slow for this caller: none now, the value later, without a second lookup.
    let slow = [Source::Npm("lent".into())];
    let started = Instant::now();
    assert_eq!(latest.of(&slow, Duration::from_millis(50)), None);
    assert!(started.elapsed() < Duration::from_millis(300));
    assert_eq!(
        latest.of(&slow, Duration::from_secs(2)).as_deref(),
        Some("3.0.0")
    );
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    // The installer's source first; a failed one gives way to the next.
    let both = [Source::OpenCode, Source::Npm("vite".into())];
    assert_eq!(
        latest.of(&both, Duration::from_secs(2)).as_deref(),
        Some("1.2.3")
    );
    // After an update, asked again.
    latest.forget(&fast);
    assert_eq!(
        latest.of(&fast, Duration::from_secs(2)).as_deref(),
        Some("1.2.3")
    );
    assert_eq!(reads.load(Ordering::SeqCst), 4);
}
