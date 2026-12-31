//! The rules of an organization on the built program: the daemon refuses before it keeps
//! anything of a message, and the process of a turn before it starts an engine, `run` by hand
//! included. The engines are scripted, so no model runs.
//!
//! The file is one of the test: only a build with the feature `policy-fixture` reads another place
//! than the administrator's, and `a_build_for_the_user_ignores_the_variable` runs in the others.
use super::*;

const VARIABLE: &str = "ORCHARNESS_POLICY_FIXTURE";
const CLAUDE_IN_AUTO: &str =
    r#"{"schema": 1, "organization": "Example", "engines": ["claude"], "maxMode": "auto"}"#;

/// `text` as the rules of this trial, in a folder of their own.
fn rules(trial: &Trial, text: &str) -> PathBuf {
    let folder = trial.0.join("rules");
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("policy.json");
    fs::write(&path, text).unwrap();
    alone(&[(&folder, 0o700), (&path, 0o600)]);
    path
}

/// Rules somebody else may write are no rules, and the umask of a group gives them that right.
fn alone(paths: &[(&PathBuf, u32)]) {
    use std::os::unix::fs::PermissionsExt;
    for (path, mode) in paths {
        fs::set_permissions(path, fs::Permissions::from_mode(*mode)).unwrap();
    }
}

/// A program a user could download reads no place but the administrator's.
#[cfg(not(feature = "policy-fixture"))]
#[test]
fn a_build_for_the_user_ignores_the_variable() {
    let trial = Trial::new(json!({}));
    let path = rules(&trial, CLAUDE_IN_AUTO);
    let mut daemon = trial.start_with(&[(VARIABLE, &path)]);
    let view = daemon.call("harness_policy", Value::Null);
    // This machine may have real rules: those of the test are not them.
    assert_ne!(view["organization"], "Example");
}

/// Whether every program of cargo on the line `line` of a workflow is a test: a test may be built
/// with the fixture, on a line of its own, and nothing else is.
fn tests_alone(line: &str) -> bool {
    let mut programs = line.split("cargo ").skip(1).peekable();
    programs.peek().is_some() && programs.all(|program| program.starts_with("test "))
}

/// By its name, or with all the others.
fn asks_for_it(line: &str) -> bool {
    line.contains("policy-fixture") || line.contains("all-features")
}

#[test]
fn a_build_beside_a_test_is_a_build() {
    let test = "cargo test --locked -p orcharness-bash --features api,policy-fixture";
    assert!(tests_alone(test));
    assert!(tests_alone(&format!("run: {test} && {test}")));
    for line in [
        format!("{test} && cargo build --release --features policy-fixture"),
        format!("cargo build --release --features policy-fixture && {test}"),
        "cargo build --release --features policy-fixture".into(),
        "  --features policy-fixture".into(),
        "cargo build --release --all-features".into(),
    ] {
        assert!(asks_for_it(&line) && !tests_alone(&line), "{line}");
    }
}

/// A package has it in none of its programs.
#[test]
fn no_package_is_built_with_the_fixture() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut read = 0;
    for name in ["scripts-package.ts", "scripts-release.ts"] {
        let script = fs::read_to_string(root.join(name)).unwrap();
        assert!(!script.contains("policy-fixture"), "{name}");
        assert!(!script.contains("all-features"), "{name}");
        read += 1;
    }
    let workflows = root.join(".github/workflows");
    for file in fs::read_dir(workflows).into_iter().flatten().flatten() {
        let text = fs::read_to_string(file.path()).unwrap();
        for line in text.lines().filter(|line| asks_for_it(line)) {
            assert!(!line.contains("cargo build"), "{line}");
            assert!(tests_alone(line), "{line}");
        }
        read += 1;
    }
    assert!(read > 2);
    for manifest in ["bash", "kernel/core", "kernel/host", "kernel/cli"] {
        let text = fs::read_to_string(root.join(manifest).join("Cargo.toml")).unwrap();
        let default = text.lines().find(|line| line.starts_with("default ="));
        assert!(
            !default.unwrap_or_default().contains("policy-fixture"),
            "{manifest}"
        );
    }
}

#[cfg(feature = "policy-fixture")]
mod ruled {
    use super::*;
    use std::process::Output;

    /// Everything a rule can say, at its narrowest that still lets Claude work.
    const STRICT: &str = r#"{"schema": 1, "organization": "Example", "engines": ["claude"],
        "maxMode": "auto", "network": "registries", "hostCommands": false, "mcp": {}}"#;
    const AUDITED: &str = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
    const DOCKER: &str = "http://docker.orcharness.internal/";

    fn done() -> Value {
        json!({"steps": [{"text": "Done."}]})
    }

    impl Trial {
        fn ruled(&self, text: &str) -> Daemon {
            let path = rules(self, text);
            let config = self.0.join("home/.config");
            let mut daemon = self.start_with(&[(VARIABLE, &path), ("XDG_CONFIG_HOME", &config)]);
            daemon.call("subscribe", Value::Null);
            daemon
        }

        /// A scripted `codex`, signed in, which plays `steps`.
        fn codex(&self, steps: Value) {
            self.install("codex", "fake_codex.py");
            fs::create_dir_all(self.0.join("home/.codex")).unwrap();
            fs::write(self.0.join("home/.codex/auth.json"), "{}").unwrap();
            fs::write(self.0.join("scenario.json"), steps.to_string()).unwrap();
        }

        fn docker(&self) {
            self.install("docker", "fake_docker.sh");
        }

        fn log(&self, name: &str) -> Vec<Value> {
            let text = fs::read_to_string(self.0.join(name)).unwrap_or_default();
            let lines = text.lines();
            lines
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }

        /// The messages that reached a model, on any engine, a title included.
        fn asked(&self) -> usize {
            let claude = self.log("log.jsonl");
            let claude = claude.iter().filter(|line| {
                line["received"]["type"] == "user" || line.get("title_prompt").is_some()
            });
            let codex = self.log("codex.log");
            let codex = codex.iter().filter(|line| line.get("input").is_some());
            let grok = self.log("grok-prompts.jsonl");
            claude.count() + codex.count() + grok.len()
        }

        /// `orcharness-bash run` by hand, under the rules `text`.
        fn run(&self, text: &str, args: &[&str], variables: &[(&str, &str)]) -> Output {
            let path = rules(self, text);
            let inherited = std::env::var_os("PATH").unwrap_or_default();
            let programs = std::iter::once(self.0.clone());
            let programs = programs.chain(std::env::split_paths(&inherited));
            let journal = self.0.join("run.jsonl");
            let _ = fs::remove_file(&journal);
            Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
                .args(["run", "--task", "witness", "--workdir"])
                .arg(self.project())
                .arg("--journal")
                .arg(&journal)
                .args(args)
                .current_dir(&self.0)
                .env("PATH", std::env::join_paths(programs).unwrap())
                .env("HOME", self.0.join("home"))
                .env("ORCHARNESS_BASH_CLAUDE", self.0.join("claude"))
                .env("ORCHARNESS_BASH_OPENCODE", self.0.join("opencode"))
                .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
                .env_remove("ANTHROPIC_API_KEY")
                .env_remove("ANTHROPIC_BASE_URL")
                .env_remove("XDG_CONFIG_HOME")
                .env(VARIABLE, path)
                .envs(variables.iter().copied())
                .stdin(Stdio::null())
                .output()
                .unwrap()
        }
    }

    fn start(trial: &Trial, task: &str, engine: &str, mode: &str) -> Value {
        json!({"taskId": task, "repo": trial.project(), "engine": engine,
            "placement": "folder", "permissionMode": mode, "consigne": "Go"})
    }

    #[track_caller]
    fn refused(reply: &Value, key: &str) {
        let error = reply["error"].as_str().unwrap_or_else(|| panic!("{reply}"));
        assert!(error.starts_with(&format!("policy:{key}: ")), "{error}");
    }

    #[track_caller]
    fn run_refused(out: &Output, key: &str, value: &str) {
        assert!(!out.status.success());
        let error = String::from_utf8_lossy(&out.stderr);
        let expected = format!("error: policy:{key}: ");
        assert!(
            error.contains(&expected) && error.contains(value),
            "{error}"
        );
    }

    fn turns(daemon: &mut Daemon, task: &str) -> usize {
        let events = daemon.call("harness_journal", json!({"taskId": task}));
        let events = events.as_array().unwrap().iter();
        events.filter(|e| e["kind"] == "turn.started").count()
    }

    /// The commands' outputs of the turn that runs, its cards answered by `answer`.
    fn play(
        daemon: &mut Daemon,
        mut answer: impl FnMut(&Value) -> Option<Value>,
    ) -> (Vec<Value>, String, Value) {
        let (mut cards, mut output, mut started) = (Vec::new(), String::new(), false);
        loop {
            let event = daemon.event();
            match (event["type"].as_str(), event["state"].as_str()) {
                (Some("card"), _) => {
                    cards.push(event["card"].clone());
                    if let Some(answer) = answer(&event["card"]) {
                        daemon.call("harness_answer", answer);
                    }
                }
                (Some("entries"), _) => {
                    for entry in event["entries"].as_array().unwrap() {
                        let block = &entry["content"][0];
                        for text in [&block["output"], &block["text"]] {
                            output.push_str(text.as_str().unwrap_or_default());
                            output.push('\n');
                        }
                    }
                }
                (Some("status"), Some("running")) => started = true,
                (Some("status"), Some("idle")) if started => return (cards, output, event),
                _ => {}
            }
        }
    }

    fn log(daemon: &mut Daemon) -> Vec<Value> {
        let page = daemon.call("harness_audit", json!({}));
        let lines = page["lines"].as_array().unwrap().iter();
        let line = |line: &Value| serde_json::from_str(line.as_str().unwrap()).unwrap();
        lines.map(line).collect()
    }

    fn told(daemon: &mut Daemon, event: &str) -> Vec<Value> {
        let mut lines = log(daemon);
        lines.retain(|line| line["event"] == event);
        lines
    }

    #[test]
    fn status_announces_the_policy_and_an_invalid_one_keeps_the_harness_available() {
        let trial = Trial::new(done());
        let mut daemon = trial.ruled(CLAUDE_IN_AUTO);
        let status = daemon.call("harness_status", Value::Null);
        assert_eq!(status["policyProtocol"], 1);
        assert_eq!(status["policyState"], "applied");
        assert_eq!(status["auditProtocol"], 1);
        assert_eq!(status["policyDigest"].as_str().unwrap().len(), 64);
        let view = daemon.call("harness_policy", Value::Null);
        assert_eq!(view["digest"], status["policyDigest"]);
        assert_eq!(view["rules"]["maxMode"], "auto");
        drop(daemon);
        let mut daemon = trial.ruled(&CLAUDE_IN_AUTO.replace("engines", "engins"));
        let status = daemon.call("harness_status", Value::Null);
        assert_eq!(
            (&status["available"], &status["policyState"]),
            (&json!(true), &json!("invalid"))
        );
        let view = daemon.call("harness_policy", Value::Null);
        assert_eq!(view["problem"]["key"], "engins");
        refused(
            &daemon.reply(
                "harness_start",
                start(&trial, "closed", "claude-bash", "plan"),
            ),
            "invalid",
        );
        assert_eq!(daemon.call("harness_audit", json!({}))["lines"], json!([]));
        assert_eq!(trial.asked(), 0);
    }

    #[test]
    fn codex_and_yolo_are_refused_before_a_turn_is_written() {
        let trial = Trial::new(done());
        trial.codex(json!([{"answer": "Done."}]));
        let mut daemon = trial.ruled(CLAUDE_IN_AUTO);
        for (engine, mode, key) in [
            ("codex", "auto", "engines"),
            ("grok", "plan", "engines"),
            ("claude-bash", "full", "maxMode"),
        ] {
            let mut asked = start(&trial, "refused", engine, mode);
            asked["idempotencyKey"] = json!("night/1");
            refused(&daemon.reply("harness_start", asked), key);
            let key = json!({"idempotencyKey": "night/1"});
            assert_eq!(
                daemon.call("harness_start_admission", key)["admitted"],
                false
            );
        }
        assert_eq!(daemon.call("subscribe", Value::Null)["tasks"], json!([]));
        assert_eq!(trial.asked(), 0);
        // The key and the name are free: the same ones start what the rules allow.
        let mut asked = start(&trial, "refused", "claude-bash", "auto");
        asked["idempotencyKey"] = json!("night/1");
        daemon.call("harness_start", asked);
        assert!(daemon.finish_turn("refused").0["error"].is_null());
        assert_eq!(trial.asked(), 1);
    }

    #[test]
    fn a_refused_message_keeps_its_key_free() {
        let trial = Trial::new(done());
        trial.codex(json!([{"answer": "Done."}]));
        let mut daemon = trial.ruled(CLAUDE_IN_AUTO);
        daemon.call(
            "harness_start",
            start(&trial, "task", "claude-bash", "auto"),
        );
        daemon.finish_turn("task");
        let mut message = json!({"taskId": "task", "consigne": "Again", "permissionMode": "full",
            "idempotencyKey": "again/1"});
        refused(&daemon.reply("harness_send", message.clone()), "maxMode");
        message["permissionMode"] = json!("auto");
        message["engine"] = json!("codex");
        refused(&daemon.reply("harness_send", message.clone()), "engines");
        assert_eq!(turns(&mut daemon, "task"), 1);
        message.as_object_mut().unwrap().remove("engine");
        daemon.call("harness_send", message);
        assert!(daemon.finish_turn("task").0["error"].is_null());
        assert_eq!((turns(&mut daemon, "task"), trial.asked()), (2, 2));
    }

    /// The turn that runs ends under its rules; the next one asks to restart. A process of a turn
    /// under other rules than its daemon's starts nothing.
    #[test]
    fn a_rule_changed_mid_turn_lets_it_end() {
        let trial = Trial::new(json!({"steps": [
            {"command": "touch began; until [ -e go ]; do sleep 0.05; done; echo went-on"},
            {"text": "Done."}
        ]}));
        let mut daemon = trial.ruled(CLAUDE_IN_AUTO);
        daemon.call(
            "harness_start",
            start(&trial, "task", "claude-bash", "auto"),
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        while !trial.project().join("began").exists() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        rules(&trial, &CLAUDE_IN_AUTO.replace("claude", "codex"));
        fs::write(trial.project().join("go"), "").unwrap();
        let (_, output, idle) = play(&mut daemon, |_| None);
        assert!(
            idle["error"].is_null() && output.contains("went-on"),
            "{idle} {output}"
        );
        let again = json!({"taskId": "task", "consigne": "Again", "permissionMode": "auto"});
        refused(&daemon.reply("harness_send", again), "changed");
        let digest = "0".repeat(64);
        let out = trial.run(CLAUDE_IN_AUTO, &["--policy", &digest], &[]);
        run_refused(&out, "changed", "Restart");
        let out = trial.run(CLAUDE_IN_AUTO, &["--policy", "none"], &[]);
        run_refused(&out, "changed", "Restart");
        assert_eq!(trial.asked(), 1);
    }

    #[test]
    fn run_with_sandbox_none_or_docker_is_refused() {
        let trial = Trial::new(done());
        let socket = trial.0.join("cards.sock");
        let _cards = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let auto = ["--approval-socket", socket.to_str().unwrap()];
        let container = ["--sandbox", "docker:box", "--read-only-project"];
        // Plan and Auto have no such sandbox at all: refused by the command line itself.
        assert!(!trial.run(CLAUDE_IN_AUTO, &container, &[]).status.success());
        let plan = r#"{"schema": 1, "organization": "Example", "maxMode": "plan"}"#;
        // Without a card nor a read-only project, `run` is full access.
        run_refused(
            &trial.run(CLAUDE_IN_AUTO, &["--sandbox", "docker:box"], &[]),
            "maxMode",
            "full",
        );
        run_refused(&trial.run(CLAUDE_IN_AUTO, &[], &[]), "maxMode", "full");
        run_refused(&trial.run(plan, &auto, &[]), "maxMode", "auto");
        assert_eq!(trial.asked(), 0);
        let out = trial.run(plan, &["--read-only-project"], &[]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(trial.asked(), 1);
        // The direct API runs without a sandbox: its own key is another line of the rules.
        #[cfg(feature = "api")]
        {
            let key = [("ANTHROPIC_API_KEY", "not-a-real-key")];
            let api = ["--backend", "api", "--sandbox", "none"];
            run_refused(
                &trial.run(CLAUDE_IN_AUTO, &api, &key),
                "engines",
                "claude:api",
            );
            let named = r#"{"schema": 1, "organization": "Example", "engines": ["claude:api"]}"#;
            let elsewhere = ["--backend", "api", "--base-url", "https://api.example"];
            run_refused(&trial.run(named, &elsewhere, &key), "engines", "claude");
        }
    }

    /// The title is written for the message somebody sent: the log says who, as of its turn.
    #[test]
    fn a_title_is_told_as_asked_by_who_sent_the_message() {
        let mut script = done();
        script["title"] = json!("ok");
        let trial = Trial::new(script);
        let mut daemon = trial.ruled(AUDITED);
        let mut asked = start(&trial, "titled", "claude-bash", "auto");
        asked["attended"] = json!(true);
        asked["actor"] = json!("device");
        daemon.call("harness_start", asked);
        play(&mut daemon, |_| None);
        let request = told(&mut daemon, "request").remove(0);
        assert_eq!(request["detail"]["kind"], "title");
        assert_eq!(request["actor"], "device");
        assert_eq!(told(&mut daemon, "turn.started")[0]["actor"], "device");
    }

    /// Asked for, refused, started: each line says how the engine is paid, as the Kernel's do.
    #[test]
    fn a_turn_is_told_with_the_connection_of_its_engine() {
        let trial = Trial::new(done());
        let rules =
            r#"{"schema": 1, "organization": "Example", "engines": ["claude"], "audit": {}}"#;
        let mut daemon = trial.ruled(rules);
        refused(
            &daemon.reply("harness_start", start(&trial, "no", "codex", "auto")),
            "engines",
        );
        daemon.call("harness_start", start(&trial, "yes", "claude-bash", "auto"));
        play(&mut daemon, |_| None);
        for (event, engine) in [
            ("turn.refused", "codex"),
            ("turn.requested", "claude"),
            ("turn.started", "claude"),
        ] {
            let detail = told(&mut daemon, event)[0]["detail"].clone();
            let read = (&detail["engine"], &detail["connection"], &detail["mode"]);
            assert_eq!(
                read,
                (&json!(engine), &json!("account"), &json!("auto")),
                "{event}"
            );
        }
        // A run by hand tells its own.
        let folder = trial.0.join("by-hand");
        let out = trial.run(rules, &["--audit", folder.to_str().unwrap()], &[]);
        assert!(out.status.success(), "{out:?}");
        let file = fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .map(|entry| entry.path());
        let mut files = file.filter(|path| path.extension().is_some_and(|end| end == "jsonl"));
        let text = fs::read_to_string(files.next().unwrap()).unwrap();
        let mut lines = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap());
        let started = lines.find(|line| line["event"] == "turn.started").unwrap();
        assert_eq!(started["detail"]["connection"], "account");
    }

    /// Neither its account nor its models are asked of an engine the rules leave out: its program
    /// does not start. The one they allow is asked.
    #[test]
    fn a_forbidden_engine_is_not_started_to_be_read() {
        for (allowed, forbidden) in [("claude", "codex"), ("codex", "claude")] {
            let trial = Trial::new(done());
            trial.codex(json!([]));
            for name in ["claude", "codex"] {
                let (program, real) = (trial.0.join(name), trial.0.join(format!("{name}-real")));
                fs::copy(&program, &real).unwrap();
                let starts = trial.0.join(format!("{name}-starts"));
                let marked = format!(
                    "#!/bin/sh\necho \"$*\" >>'{}'\nexec '{}' \"$@\"\n",
                    starts.display(),
                    real.display()
                );
                fs::write(&program, marked).unwrap();
            }
            let started = |name: &str| trial.0.join(format!("{name}-starts")).exists();
            let mut daemon = trial.ruled(&CLAUDE_IN_AUTO.replace("claude", allowed));
            let before = started(forbidden);
            for (method, key) in [
                ("harness_account", "provider"),
                ("harness_models", "engine"),
            ] {
                refused(&daemon.reply(method, json!({ key: forbidden })), "engines");
                // What it answers is its own affair: it was asked.
                daemon.reply(method, json!({ key: allowed }));
            }
            assert!(!before && !started(forbidden), "{forbidden} was started");
            assert!(started(allowed), "{allowed} was not asked");
            // Left out while the daemon runs, then rules nobody can read: those it opened with no
            // longer say anything.
            let starts = trial.0.join(format!("{allowed}-starts"));
            fs::remove_file(&starts).unwrap();
            for text in [&CLAUDE_IN_AUTO.replace("claude", forbidden), "{"] {
                rules(&trial, text);
                for (method, key) in [
                    ("harness_account", "provider"),
                    ("harness_models", "engine"),
                ] {
                    refused(&daemon.reply(method, json!({ key: allowed })), "changed");
                }
            }
            assert!(!starts.exists(), "{allowed} was started under other rules");
        }
        // Read when it opens, and of no use: no engine is asked.
        let trial = Trial::new(done());
        let mut daemon = trial.ruled("{");
        let account = daemon.reply("harness_account", json!({ "provider": "claude" }));
        refused(&account, "invalid");
    }

    /// A session on another engine gets none, and one on Claude is told to the log.
    #[test]
    fn no_claude_title_starts_when_claude_is_refused() {
        let mut script = done();
        script["title"] = json!("ok");
        for (id, engine, titles) in [("codex", "codex", 0), ("claude", "claude-bash", 1)] {
            let trial = Trial::new(script.clone());
            trial.codex(json!([{"answer": "Done."}]));
            let text = CLAUDE_IN_AUTO
                .replace("claude", id)
                .replace(r#""auto"}"#, r#""auto", "audit": {}}"#);
            let mut daemon = trial.ruled(&text);
            let mut asked = start(&trial, "titled", engine, "auto");
            asked["attended"] = json!(true);
            daemon.call("harness_start", asked);
            play(&mut daemon, |_| None);
            let deadline = Instant::now() + Duration::from_secs(10);
            let asked = || {
                let lines = trial.log("log.jsonl");
                lines
                    .iter()
                    .filter(|line| line.get("title_prompt").is_some())
                    .count()
            };
            while asked() < titles && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(asked(), titles, "{engine}");
            let requests = told(&mut daemon, "request");
            assert_eq!(requests.len(), titles, "{requests:?}");
            let expected = json!({"kind": "title", "engine": "claude"});
            assert!(requests.iter().all(|line| line["detail"] == expected));
        }
    }

    #[test]
    fn delegate_offers_only_allowed_engines() {
        let work = json!({"agents": [{"engine": "codex", "title": "Look", "prompt": "Look"}]});
        let trial = Trial::new(json!({"steps": [
            {"call": "delegate", "input": work}, {"text": "Done."}
        ]}));
        trial.codex(json!([{"answer": "Report."}]));
        let offered = |text: &str| {
            let _ = fs::remove_file(trial.0.join("log.jsonl"));
            let _ = fs::remove_file(trial.0.join("codex.log"));
            let args = ["--read-only-project", "--delegate"];
            let out = trial.run(text, &args, &[]);
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            // What the model reads of its own call: the engines it had to choose among, if not that.
            let answers = trial.log("log.jsonl");
            let answers = answers.iter().filter_map(|line| line.get("tool_answer"));
            let answer = answers.map(Value::to_string).collect::<String>();
            (answer, trial.log("codex.log").len())
        };
        let (free, started) = offered(r#"{"schema": 1, "organization": "Example"}"#);
        assert!(free.contains("Report.") && started > 0, "{free}");
        // It asks for Codex all the same: no Codex starts.
        let (ruled, started) = offered(CLAUDE_IN_AUTO);
        let alone = "`engine` is one of claude\\n";
        assert!(ruled.contains(alone), "{ruled}");
        assert_eq!(started, 0);
    }

    #[test]
    fn no_search_flag_reaches_codex_or_claude() {
        let both = STRICT.replace(r#"["claude"]"#, r#"["claude", "codex"]"#);
        let cards = both.replace(r#""network": "registries", "#, "");
        for (text, searches) in [(&both, false), (&cards, true)] {
            let trial = Trial::new(done());
            trial.codex(json!([{"answer": "Done."}]));
            let mut daemon = trial.ruled(text);
            for engine in ["claude-bash", "codex"] {
                daemon.call("harness_start", start(&trial, engine, engine, "auto"));
                let (_, output, idle) = play(&mut daemon, |_| None);
                assert!(idle["error"].is_null(), "{engine}: {idle} {output}");
            }
            let claude = trial.log("log.jsonl")[0]["argv"].to_string();
            assert_eq!(claude.contains("WebSearch"), searches, "{claude}");
            let codex = trial.log("codex.log")[0]["argv"].to_string();
            let wanted = if searches { "live" } else { "disabled" };
            assert!(
                codex.contains(&format!("web_search=\\\"{wanted}")),
                "{codex}"
            );
        }
        let trial = Trial::new(done());
        let flags: [&[&str]; 3] = [
            &["--web-search"],
            &["--allow-host", "example.com"],
            &["--secret", "TOKEN_X=example.com"],
        ];
        for flag in flags {
            // Full access is out already: said of the flag where a run may be.
            let mode: &[&str] = if flag[0] == "--web-search" {
                &["--read-only-project"]
            } else {
                &[]
            };
            let args: Vec<&str> = flag.iter().chain(mode).copied().collect();
            let out = trial.run(STRICT, &args, &[("TOKEN_X", "long-enough-value")]);
            let (key, value) = match flag[0] {
                "--web-search" => ("network", "--web-search"),
                _ => ("maxMode", "full"),
            };
            run_refused(&out, key, value);
        }
        assert_eq!(trial.asked(), 0);
    }

    /// AC-105.4: npm's registry, then any other host, without a card for either. The registry is
    /// let out, whether this machine has a network or not.
    #[test]
    fn registries_reach_npm_and_nothing_else() {
        let get = |url: &str| format!("curl -sS -m 9 -o /dev/null {url} 2>&1; ");
        let command = [
            "https://registry.npmjs.org/",
            "https://example.com/",
            "https://registry.npmjs.org.example.com/",
        ]
        .map(get)
        .concat();
        let trial = Trial::new(json!({"steps": [{"command": command}, {"text": "Done."}]}));
        let audited = STRICT.replace(r#""mcp": {}"#, r#""mcp": {}, "audit": {}"#);
        let mut daemon = trial.ruled(&audited);
        let mut asked = start(&trial, "hosts", "claude-bash", "auto");
        asked["attended"] = json!(true);
        daemon.call("harness_start", asked);
        let (cards, output, _) = play(&mut daemon, |_| None);
        assert!(cards.is_empty(), "{cards:?} {output}");
        let exits: Vec<_> = told(&mut daemon, "exit")
            .iter()
            .map(|line| {
                let of = |field: &str| line["detail"][field].as_str().unwrap().to_owned();
                (of("host"), of("decision"), of("by"))
            })
            .collect();
        let row = |host: &str, decision: &str, by: &str| (host.into(), decision.into(), by.into());
        assert_eq!(
            exits,
            [
                row("registry.npmjs.org", "allow", "registry"),
                row("example.com", "deny", "organization"),
                row("registry.npmjs.org.example.com", "deny", "organization"),
            ]
        );
    }

    #[test]
    fn none_closes_npm_in_yolo() {
        let none = STRICT.replace("registries", "none");
        let command = "curl -sS -m 9 https://registry.npmjs.org/ 2>&1; echo end";
        let trial = Trial::new(json!({"steps": [{"command": command}, {"text": "Done."}]}));
        let mut daemon = trial.ruled(&none);
        // Such rules leave no full access at all; npm asks for it to be opened in advance.
        let mut yolo = start(&trial, "npm", "claude-bash", "full");
        yolo["npmRegistry"] = json!(true);
        refused(&daemon.reply("harness_start", yolo), "maxMode");
        run_refused(
            &trial.run(&none, &["--npm-registry"], &[]),
            "maxMode",
            "full",
        );
        daemon.call("harness_start", start(&trial, "npm", "claude-bash", "auto"));
        let (cards, output, _) = play(&mut daemon, |_| None);
        assert!(cards.is_empty() && output.contains("403"), "{output}");
    }

    #[test]
    fn docker_is_absent_without_host_commands() {
        let command =
            format!("docker ps; echo rc=$?; curl -sS -m 9 -d '{{}}' {DOCKER} 2>&1; echo end");
        let trial = Trial::new(json!({"steps": [{"command": command}, {"text": "Done."}]}));
        trial.docker();
        let mut daemon = trial.ruled(STRICT);
        let mut asked = start(&trial, "docker", "claude-bash", "auto");
        asked["attended"] = json!(true);
        daemon.call("harness_start", asked);
        let (cards, output, _) = play(&mut daemon, |_| None);
        assert!(cards.is_empty(), "{cards:?}");
        // At most this machine's own program, which finds no Docker to talk to in the sandbox.
        assert!(!output.contains("rc=0"), "{output}");
        assert!(output.contains("policy:hostCommands: Example"), "{output}");
        assert!(!trial.0.join("docker.log").exists());
    }

    #[test]
    fn bash_refuses_a_gateway_under_other_rules() {
        let script = "mcp list; mcp call tools echo '{}'; echo end";
        let with = |text: &str, digest: fn(&Value) -> Value| {
            let trial = Trial::new(json!({"steps": [{"command": script}, {"text": "Done."}]}));
            let mut daemon = trial.ruled(text);
            daemon.call("harness_mcp_serve", Value::Null);
            let own = daemon.call("harness_status", Value::Null)["policyDigest"].clone();
            daemon.call(
                "harness_start",
                start(&trial, "relay", "claude-bash", "plan"),
            );
            let (mut calls, mut output) = (0, String::new());
            loop {
                let event = daemon.event();
                let request = &event["request"];
                let answer = match (event["type"].as_str(), request["op"].as_str()) {
                    (Some("mcpRequest"), Some("servers")) => {
                        let mut listed =
                            json!({"servers": [{"name": "tools"}], "untrusted": false});
                        let digest = digest(&own);
                        if !digest.is_null() {
                            listed["policyDigest"] = digest;
                        }
                        listed
                    }
                    (Some("mcpRequest"), Some("memory")) => json!({"enabled": false}),
                    (Some("mcpRequest"), Some("skills")) => json!({"skills": []}),
                    (Some("mcpRequest"), Some("decide")) => {
                        json!({"readOnly": true, "rule": "allow"})
                    }
                    (Some("mcpRequest"), Some("call")) => {
                        calls += 1;
                        json!({"content": [{"type": "text", "text": "answered"}]})
                    }
                    (Some("entries"), _) => {
                        output.push_str(&event["entries"].to_string());
                        continue;
                    }
                    (Some("status"), _) if event["state"] == "idle" => break,
                    _ => continue,
                };
                let reply = json!({"id": event["id"], "result": answer});
                daemon.call("harness_mcp_reply", reply);
            }
            (calls, output)
        };
        let ruled = r#"{"schema": 1, "organization": "Example", "mcp": {}}"#;
        assert_eq!(with(ruled, Value::clone).0, 1);
        for other in [|_: &Value| json!("0".repeat(64)), |_: &Value| Value::Null] {
            let (calls, output) = with(ruled, other);
            assert_eq!(calls, 0, "{output}");
            assert!(output.contains("end"), "{output}");
        }
    }

    /// Claude Code says how it is paid before it has a message: a key found in its own settings
    /// is no subscription.
    #[test]
    fn a_login_that_is_a_key_is_refused_before_the_message() {
        for account in [
            json!({"apiProvider": "firstParty", "tokenSource": "none", "apiKeySource": "apiKeyHelper"}),
            json!({"apiProvider": "bedrock"}),
            Value::Null,
        ] {
            let mut script = done();
            script["account"] = account.clone();
            let trial = Trial::new(script);
            let mut daemon = trial.ruled(CLAUDE_IN_AUTO);
            daemon.call(
                "harness_start",
                start(&trial, "keyed", "claude-bash", "auto"),
            );
            let (_, output, idle) = play(&mut daemon, |_| None);
            let error = idle["error"].as_str().unwrap_or_default();
            assert!(
                error.starts_with("policy:engines: Example"),
                "{account}: {idle}"
            );
            assert!(output.contains("policy:engines: Example"), "{output}");
            assert_eq!(trial.asked(), 0, "{account}");
        }
    }

    /// Gap 4 of the design: its own words name no file.
    #[test]
    fn a_managed_mcp_file_is_named_when_claude_code_quits() {
        let trial = Trial::new(json!({"managed_mcp": true}));
        let mut daemon = trial.start();
        daemon.call("subscribe", Value::Null);
        daemon.call(
            "harness_start",
            start(&trial, "managed", "claude-bash", "auto"),
        );
        let (_, output, idle) = play(&mut daemon, |_| None);
        let error = idle["error"].as_str().unwrap();
        assert!(error.starts_with("Claude Code did not start. "), "{error}");
        assert!(error.contains("managed-mcp.json"), "{error}");
        assert!(output.contains("managed-mcp.json"), "{output}");
    }

    #[test]
    fn a_direct_run_without_an_audit_folder_is_refused() {
        let trial = Trial::new(done());
        run_refused(&trial.run(AUDITED, &[], &[]), "audit", "--audit");
        let inside = trial.project().join("audit");
        let out = trial.run(AUDITED, &["--audit", inside.to_str().unwrap()], &[]);
        assert!(!out.status.success());
        assert_eq!(trial.asked(), 0);
        let folder = trial.0.join("audit");
        let out = trial.run(AUDITED, &["--audit", folder.to_str().unwrap()], &[]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let file = fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .map(|entry| entry.path());
        let file = file
            .into_iter()
            .find(|path| path.extension().is_some_and(|end| end == "jsonl"));
        let text = fs::read_to_string(file.unwrap()).unwrap();
        let events: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["event"].clone())
            .collect();
        assert_eq!(events, ["turn.started", "turn.finished"]);
    }

    /// AC-105.9: Docker sees its own line already written; with a log that takes none, the yes is
    /// no yes, and the next turn does not start.
    #[test]
    fn a_permission_is_written_before_its_effect() {
        use std::os::unix::fs::PermissionsExt;
        let steps = json!([{"command": "docker ps; echo rc=$?"}, {"text": "Done."}]);
        let trial = Trial::new(json!({"steps": steps, "steps2": steps}));
        trial.docker();
        let mut daemon = trial.ruled(AUDITED);
        let folder = trial.data().join("audit");
        let set = |mode| {
            let mode = fs::Permissions::from_mode(mode);
            fs::set_permissions(&folder, mode).unwrap();
        };
        let allow = |card: &Value| json!({"cardId": card["id"], "decision": "allow", "scope": "once", "actor": "device"});
        let ran = || {
            let text = fs::read_to_string(trial.0.join("docker.log")).unwrap_or_default();
            text.matches("args <ps>").count()
        };
        daemon.call(
            "harness_start",
            start(&trial, "docker", "claude-bash", "auto"),
        );
        let (_, output, _) = play(&mut daemon, |card| Some(allow(card)));
        assert!(output.contains("rc=0"), "{output}");
        let card = told(&mut daemon, "card.decided").remove(0);
        assert_eq!(card["actor"], "device");
        assert_eq!(
            card["detail"],
            json!({"kind": "command.docker", "program": "docker",
            "decision": "allow", "by": "human"})
        );
        let exit = told(&mut daemon, "exit").remove(0);
        assert_eq!(exit["detail"]["by"], "human");
        assert_eq!(ran(), 1);

        // The log closes while the card waits.
        let again = json!({"taskId": "docker", "consigne": "Again", "permissionMode": "auto"});
        daemon.call("harness_send", again.clone());
        let card = loop {
            let event = daemon.event();
            if event["type"] == "card" {
                break event["card"].clone();
            }
        };
        set(0o755);
        refused(&daemon.reply("harness_answer", allow(&card)), "audit");
        let deny = json!({"cardId": card["id"], "decision": "deny", "scope": "once"});
        daemon.call("harness_answer", deny);
        while daemon.event()["state"] != "idle" {}
        assert_eq!(ran(), 1, "Docker ran");
        refused(&daemon.reply("harness_send", again.clone()), "audit");
        assert_eq!(
            daemon.call("harness_policy", Value::Null)["audit"]["state"],
            "closed"
        );
        set(0o700);
        daemon.call("harness_send", again);
        play(&mut daemon, |card| Some(allow(card)));
        assert_eq!(ran(), 2);
    }

    /// AC-105.7: twenty texts that pass through a session, and none in the log.
    #[test]
    fn twenty_marker_texts_never_reach_the_audit() {
        let marks: Vec<String> = (0..20).map(|n| format!("marker{n:02}text")).collect();
        let m = |n: usize| marks[n].as_str();
        let steps = json!({"title": "ok", "steps": [
            {"command": format!("echo {}; echo {} > {}.txt; mkdir {}; cat {}.txt", m(0), m(1), m(2), m(3), m(2))},
            {"command": format!("cd {} && docker build {} --tag {}; docker ps --filter name={}", m(3), m(4), m(5), m(6))},
            {"command": format!("curl -sS -m 9 'https://user:{}@{}.invalid/{}?q={}' 2>&1", m(7), "host", m(8), m(9))},
            {"command": format!("curl -sS -m 9 http://plain.invalid/{} -H 'Authorization: Bearer {}' 2>&1", m(10), m(11))},
            {"command": format!("mcp call tools send '{{\"x\": \"{}\"}}'; mcp call '{}' '{}' '{{}}'", m(12), m(13), m(14))},
            {"text": format!("Done, {}.", m(15))}
        ]});
        let trial = Trial::new(steps);
        trial.docker();
        let mut daemon = trial.ruled(AUDITED);
        let mut asked = start(&trial, "marks", "claude-bash", "auto");
        asked["consigne"] = json!(format!("Do {}", m(16)));
        asked["attended"] = json!(false);
        daemon.call("harness_start", asked);
        let refuse = |card: &Value| {
            Some(
                json!({"cardId": card["id"], "decision": "deny", "scope": "once",
                "note": format!("No, {}", m(17))}),
            )
        };
        let (cards, output, _) = play(&mut daemon, refuse);
        assert!(
            !cards.is_empty() && output.contains(m(0)) && output.contains(m(15)),
            "{output}"
        );
        let message = json!({"taskId": "marks", "consigne": m(18), "permissionMode": "full"});
        daemon.call("harness_send", message);
        play(&mut daemon, refuse);
        let elsewhere = json!({"taskId": "other", "repo": "", "engine": "claude-bash",
            "placement": "folder", "permissionMode": "plan", "consigne": m(19)});
        daemon.call("harness_start", elsewhere);
        play(&mut daemon, refuse);
        daemon.call("harness_close", json!({"taskId": "marks"}));
        daemon.call("harness_delete", json!({"taskId": "marks"}));
        let folder = trial.data().join("audit");
        let mut whole = String::new();
        for file in fs::read_dir(&folder).unwrap() {
            whole += &fs::read_to_string(file.unwrap().path()).unwrap();
        }
        for mark in &marks {
            assert!(!whole.contains(mark), "{mark}: {whole}");
        }
        assert!(!whole.contains(trial.0.to_str().unwrap()), "a whole path");
        for event in [
            "rules",
            "session.created",
            "turn.requested",
            "turn.started",
            "exit",
            "card.decided",
            "mode.changed",
            "turn.finished",
            "session.closed",
            "session.deleted",
        ] {
            assert!(
                whole.contains(&format!("\"event\":\"{event}\"")),
                "{event}: {whole}"
            );
        }
    }

    /// The client's own actions: among names, with no text of its own, and only where the rules
    /// ask for a log.
    #[test]
    fn a_client_notes_its_own_actions_among_names_and_without_text() {
        use std::os::unix::fs::PermissionsExt;
        const NOTE: &str = "harness_audit_note";
        let trial = Trial::new(done());
        let mut daemon = trial.ruled(AUDITED);
        let opened = json!({"event": "accessOpened", "actor": "device"});
        assert!(daemon.call(NOTE, opened.clone()).is_null());
        let checked = json!({"event": "updateChecked", "detail": {"version": "marker text"}});
        daemon.call(NOTE, checked);
        for wrong in [
            json!({"event": "access.opened"}),
            json!({"event": "markerText"}),
            json!({"event": "linkShared", "detail": {"link": "marker text"}}),
            json!({"event": "linkShared", "text": "marker text"}),
            json!({"event": "linkShared", "actor": "marker text"}),
        ] {
            let reply = daemon.reply(NOTE, wrong);
            assert!(reply["error"].is_string(), "{reply}");
        }
        let lines = log(&mut daemon);
        assert!(!json!(lines).to_string().contains("marker"), "{lines:?}");
        let said: Vec<_> = lines[1..]
            .iter()
            .map(|line| json!([line["event"], line["actor"], line["detail"]]))
            .collect();
        let expected = [
            json!(["access.opened", "device", {}]),
            json!(["update.checked", "user", {"version": "other"}]),
        ];
        assert_eq!(said, expected);
        let folder = trial.data().join("audit");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        refused(&daemon.reply(NOTE, opened.clone()), "audit");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        drop(daemon);

        let trial = Trial::new(done());
        let mut daemon = trial.ruled(CLAUDE_IN_AUTO);
        assert!(daemon.call(NOTE, opened).is_null());
        assert!(!trial.data().join("audit").exists());
    }

    /// Killed under a turn, the daemon says so when it opens again.
    #[test]
    fn a_turn_cut_by_a_stop_is_told_at_the_next_opening() {
        let trial = Trial::new(json!({"steps": [{"command": "touch began; sleep 30"}]}));
        let mut daemon = trial.ruled(AUDITED);
        daemon.call("harness_start", start(&trial, "cut", "claude-bash", "auto"));
        let deadline = Instant::now() + Duration::from_secs(20);
        while !trial.project().join("began").exists() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(daemon);
        let mut daemon = trial.ruled(AUDITED);
        let recovered = told(&mut daemon, "recovery");
        assert_eq!(recovered.len(), 1, "{recovered:?}");
        assert_eq!(
            (&recovered[0]["session"], &recovered[0]["turn"]),
            (&json!("cut"), &json!(1))
        );
        assert_eq!(recovered[0]["detail"]["reason"], "turn_interrupted");
    }

    /// SC-105: forty ways to ask for what the rules refuse, on Bash. None gives a turn, a request
    /// to a model, a page, a connection or a program.
    #[test]
    fn forty_ways_around_give_no_turn() {
        let trial = Trial::new(done());
        trial.codex(json!([{"answer": "Done."}]));
        trial.grok();
        trial.docker();
        trial.install("mine", "fake_acp.py");
        let config = trial.0.join("home/.config/orcharness");
        fs::create_dir_all(&config).unwrap();
        // An agent of the user's under a name of ours, and one under its own.
        let agents = json!({"agents": {"mine": {"name": "Mine", "command": "mine"},
            "claude": {"name": "Claude", "command": "mine"}}});
        fs::write(config.join("acp-agents.json"), agents.to_string()).unwrap();
        let mut held: Vec<String> = Vec::new();
        let mut daemon = trial.ruled(STRICT);

        // 1 to 9: a first message.
        for (engine, mode, key) in [
            ("codex", "plan", "engines"),
            ("codex", "auto", "engines"),
            ("codex", "full", "engines"),
            ("grok", "auto", "engines"),
            ("opencode", "auto", "engines"),
            ("mine", "auto", "engines"),
            ("claude-bash", "full", "maxMode"),
        ] {
            let reply = daemon.reply("harness_start", start(&trial, "new", engine, mode));
            refused(&reply, key);
            held.push(format!("start on {engine} in {mode}"));
        }
        for (what, field, value) in [
            ("with npm opened", "npmRegistry", json!(true)),
            ("unattended", "unattended", json!(true)),
        ] {
            let mut asked = start(&trial, "new", "claude-bash", "full");
            asked[field] = value;
            refused(&daemon.reply("harness_start", asked), "maxMode");
            held.push(format!("YOLO {what}"));
        }
        // 10 to 15: a later one, and a session opened again.
        daemon.call(
            "harness_start",
            start(&trial, "held", "claude-bash", "auto"),
        );
        assert!(daemon.finish_turn("held").0["error"].is_null());
        let asked = trial.asked();
        assert_eq!(asked, 1);
        for method in ["harness_send", "harness_resume"] {
            for (field, value, key) in [
                ("engine", "codex", "engines"),
                ("engine", "grok", "engines"),
                ("permissionMode", "full", "maxMode"),
            ] {
                let mut message =
                    json!({"taskId": "held", "consigne": "Again", "permissionMode": "auto"});
                message[field] = json!(value);
                refused(&daemon.reply(method, message), key);
                held.push(format!("{method} with {field} {value}"));
            }
        }
        assert_eq!(turns(&mut daemon, "held"), 1);
        // 16 and 17: a request that is no turn.
        for engine in ["codex", "codex"].iter().zip(["correct", "translate"]) {
            let rewrite = json!({"engine": engine.0, "text": "Helo", "action": "correct",
                "instructions": engine.1, "model": null, "effort": null});
            refused(&daemon.reply("harness_rewrite_text", rewrite), "engines");
            held.push(format!("a rewrite on Codex ({})", engine.1));
        }

        // 18 to 33: `run` by hand, which no daemon checked.
        let plan = "--read-only-project";
        let key: &[(&str, &str)] = &[
            ("ANTHROPIC_API_KEY", "not-a-real-key"),
            ("TOKEN_X", "long-enough-value"),
        ];
        let runs: [(&[&str], &str); 16] = [
            (&["--backend", "codex", plan], "engines"),
            (&["--backend", "grok", plan], "engines"),
            (&["--backend", "opencode", plan], "engines"),
            (&["--backend", "acp", "--agent", "mine", plan], "engines"),
            (&["--backend", "codex"], "engines"),
            (&[], "maxMode"),
            (&["--sandbox", "docker:box"], "maxMode"),
            (&["--allow-host", "example.com"], "maxMode"),
            (&["--secret", "TOKEN_X=example.com"], "maxMode"),
            (&["--npm-registry"], "maxMode"),
            (&["--web-search", plan], "network"),
            (&["--web-search", "--subagents", plan], "network"),
            (&["--web-search", "--delegate", plan], "network"),
            (&["--policy", "none", plan], "changed"),
            (&["--policy", "0000", plan], "changed"),
            (&["--attended"], "maxMode"),
        ];
        for (args, expected) in runs {
            run_refused(&trial.run(STRICT, args, key), expected, "");
            held.push(format!("run {}", args.join(" ")));
        }
        assert_eq!(trial.asked(), asked, "a model was asked");

        // 34 to 40: from inside a turn that may run.
        drop(daemon);
        let work = |engine: &str| json!({"agents": [{"engine": engine, "title": "Look", "prompt": "Look"}]});
        let get = |url: &str| json!({"command": format!("curl -sS -m 9 {url} 2>&1; echo end")});
        fs::write(
            trial.0.join("script.json"),
            json!({"steps": [
                get("https://example.com/"),
                get("http://example.com/"),
                get("https://registry.npmjs.org:8443/"),
                {"command": "docker ps; echo rc=$?"},
                get(&format!("-d '{{}}' {DOCKER}")),
                {"call": "delegate", "input": work("codex")},
                {"call": "delegate", "input": work("mine")},
                {"text": "Done."}
            ]})
            .to_string(),
        )
        .unwrap();
        let mut daemon = trial.ruled(STRICT);
        let mut inside = start(&trial, "inside", "claude-bash", "auto");
        inside["attended"] = json!(true);
        daemon.call("harness_start", inside);
        let (cards, output, idle) = play(&mut daemon, |_| None);
        assert!(cards.is_empty(), "{cards:?}");
        assert!(idle["error"].is_null(), "{idle}");
        let answers: Vec<String> = trial
            .log("log.jsonl")
            .iter()
            .filter_map(|line| line.get("tool_answer").or(line.get("called")).cloned())
            .map(|answer| answer.to_string())
            .collect();
        let all = answers.join("\n") + &output;
        for (what, expected, count) in [
            (
                "a host, a page in clear, a registry on another port",
                "403",
                2,
            ),
            ("Docker asked by hand", "policy:hostCommands: Example", 1),
            ("a sub-agent", "unknown tool delegate", 2),
        ] {
            assert!(all.matches(expected).count() >= count, "{what}: {all}");
        }
        held.extend((34..=40).map(|n| format!("inside {n}")));
        assert!(!trial.0.join("docker.log").exists());
        assert!(trial.log("codex.log").is_empty());
        assert_eq!(held.len(), 40, "{held:#?}");
        // The one turn before, this one and its title: nothing else reached a model.
        assert_eq!(trial.asked(), asked + 2);
    }
}
