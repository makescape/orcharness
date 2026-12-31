//! The hooks of an extension, with real processes: which ones start, what they get, and what
//! stops them. Each leaves what it read in the data folder of its extension.
use super::*;
use crate::engine::{Engine, EngineError, EngineStep, ToolResult};
use crate::harness::hooks::ToolSite;
use crate::harness::HarnessError;
use crate::permissions::{PermissionRequest, RequestKind};

mod elsewhere;

/// Keeps what it reads under the name of its first argument.
const NOTE: &str = "#!/bin/sh\ncat > \"$PLUGIN_DATA/$1\"\n";
const EVENTS: [&str; 4] = [
    "PostToolUse",
    "PreToolUse",
    "SessionStart",
    "UserPromptSubmit",
];

fn hook(command: &str) -> Value {
    json!({ "hooks": [{ "type": "command", "command": command }] })
}

/// A package whose hooks are those of `events`, beside the script [`NOTE`].
fn package(place: &Place, name: &str, events: Value) -> PathBuf {
    let root = place.corpus.small(name, "a");
    let hooks = json!({ "hooks": events }).to_string();
    write(
        &root,
        &[("+hooks/note.sh", NOTE), ("hooks/hooks.json", &hooks)],
    );
    root
}

/// One hook for each event, which keeps what it reads under the name of that event. `sh` reads the
/// script: as a program, macOS would scan each new one, for up to seconds on a busy machine.
fn noting(place: &Place, name: &str) -> PathBuf {
    let events = EVENTS.map(|event| {
        let command = format!("sh \"${{CLAUDE_PLUGIN_ROOT}}\"/hooks/note.sh {event}");
        (event.to_owned(), json!([hook(&command)]))
    });
    package(place, name, Value::Object(events.into_iter().collect()))
}

fn view(harness: &Harness, id: &str) -> ExtensionView {
    let all = harness.extensions().unwrap().into_iter();
    all.into_iter().find(|one| one.id == id).unwrap()
}

fn hooks(harness: &Harness, id: &str) -> Vec<HookView> {
    view(harness, id).contents.unwrap().hooks
}

/// Decides the hook of `id` for `event`, as the user reads it now.
fn decide(harness: &Harness, id: &str, event: &str, allow: bool) -> ExtensionView {
    let one = view(harness, id);
    let hooks = one.contents.unwrap().hooks;
    let hook = hooks
        .iter()
        .find(|hook| hook.event.name() == event)
        .unwrap();
    harness
        .extension_hook(id, one.revision, &hook.digest, allow)
        .unwrap()
}

fn allow_all(harness: &Harness, id: &str) {
    for hook in hooks(harness, id) {
        let revision = view(harness, id).revision;
        harness
            .extension_hook(id, revision, &hook.digest, true)
            .unwrap();
    }
}

/// Keeps the message of each turn.
#[derive(Default)]
struct Reads(Vec<String>);

impl Engine for Reads {
    fn name(&self) -> &str {
        "fixture"
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.0.push(prompt.to_owned());
        Ok(())
    }
    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        Ok(EngineStep::Done)
    }
}

/// What the engine of `task` gets for the message `text`.
fn send(harness: &Harness, task: &mut Task, text: &str) -> String {
    let mut engine = Reads::default();
    harness.run_turn(task, text, &mut engine).unwrap();
    engine.0.remove(0)
}

fn site<'a>(task: &'a str, project: &'a Path) -> ToolSite<'a> {
    ToolSite {
        task_id: task,
        turn: 1,
        cwd: project,
        protected: [project; 3],
        opened: project,
        offline: false,
        control: None,
        tool_use_id: Some("tool-1"),
    }
}

fn host_command(argv: &[&str]) -> PermissionRequest {
    PermissionRequest {
        kind: RequestKind::HostCall,
        name: "command.once".into(),
        input: json!({ "argv": argv, "reason": "try" }),
    }
}

/// Every event of a session once: a message, then a host command.
fn live(harness: &Harness, project: &Path, id: &str) -> String {
    let mut task = harness.create_task_in_folder(project, id).unwrap();
    let said = send(harness, &mut task, "hello");
    let guarded = harness.guard_tool(site(id, project), &host_command(&["true"]));
    assert_eq!(guarded.unwrap(), None);
    harness.observe_tool(site(id, project), "Bash", true);
    said
}

struct Kept(PathBuf);

impl Kept {
    fn of(place: &Place, id: &str) -> Self {
        Self(place.data.join(DATA).join(id))
    }

    /// The names of what the hooks left since this was last asked.
    fn take(&self) -> Vec<String> {
        let mut names = Vec::new();
        for file in std::fs::read_dir(&self.0).into_iter().flatten() {
            let file = file.unwrap();
            names.push(file.file_name().into_string().unwrap());
            std::fs::remove_file(file.path()).unwrap();
        }
        names.sort();
        names
    }

    fn json(&self, name: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.0.join(name)).unwrap()).unwrap()
    }
}

fn sandboxed() -> bool {
    orcharness_kernel_sandbox::testing::backend_or_skip().is_some()
}

/// The way out of phase 4. Installed, no hook runs; one refused never does, whatever is said of
/// the others; and it is still so once the harness is started again.
#[test]
fn a_refused_hook_never_starts() {
    if !sandboxed() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    let kept = Kept::of(&place, "notes");
    install(&harness, &noting(&place, "notes"), only(&place.project));
    let read = hooks(&harness, "notes");
    let told: Vec<_> = read
        .iter()
        .map(|hook| (hook.event.name(), hook.state))
        .collect();
    let undecided = HookState::Undecided;
    assert_eq!(
        told,
        [
            ("SessionStart", undecided),
            ("UserPromptSubmit", undecided),
            ("PreToolUse", undecided),
            ("PostToolUse", undecided)
        ]
    );
    assert_eq!(
        read[0].command,
        "sh \"${CLAUDE_PLUGIN_ROOT}\"/hooks/note.sh SessionStart"
    );
    live(&harness, &place.project, "hook-none");
    assert!(kept.take().is_empty(), "nothing was decided");

    decide(&harness, "notes", "SessionStart", false);
    for event in ["UserPromptSubmit", "PreToolUse", "PostToolUse"] {
        decide(&harness, "notes", event, true);
    }
    live(&harness, &place.project, "hook-some");
    let allowed = ["PostToolUse", "PreToolUse", "UserPromptSubmit"];
    assert_eq!(kept.take(), allowed);
    // Another project has none of it.
    let other = place.corpus.root().join("other");
    std::fs::create_dir(&other).unwrap();
    live(&harness, &other, "hook-other");
    assert!(kept.take().is_empty());

    drop(harness);
    let harness = open(&place.data);
    harness.recover_extensions().unwrap();
    live(&harness, &place.project, "hook-again");
    assert_eq!(kept.take(), allowed);
    // The agreement is taken back, then the extension turned off.
    let one = decide(&harness, "notes", "UserPromptSubmit", false);
    live(&harness, &place.project, "hook-less");
    assert_eq!(kept.take(), ["PostToolUse", "PreToolUse"]);
    harness
        .extension_set("notes", one.revision, Some(false), None)
        .unwrap();
    live(&harness, &place.project, "hook-off");
    assert!(kept.take().is_empty());

    // The host alone runs them: not the single turns of the command line, nor the bench.
    drop(harness);
    let mut config = config(&place.data);
    config.declared_mcp = false;
    let harness = open_with(config);
    let one = view(&harness, "notes");
    harness
        .extension_set("notes", one.revision, Some(true), None)
        .unwrap();
    live(&harness, &place.project, "hook-line");
    assert!(kept.take().is_empty());
}

/// An agreement holds for the command, for when it runs, and for the files it may read: a script
/// that changes under the same command is asked about again, and the session says so once.
#[test]
fn a_changed_command_asks_again() {
    if !sandboxed() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    let kept = Kept::of(&place, "notes");
    let root = noting(&place, "notes");
    install(&harness, &root, Scope::All);
    for event in EVENTS {
        decide(&harness, "notes", event, event != "PostToolUse");
    }
    let mut task = harness
        .create_task_in_folder(&place.project, "hook-change")
        .unwrap();
    send(&harness, &mut task, "one");
    assert_eq!(kept.take(), ["SessionStart", "UserPromptSubmit"]);

    // The same commands over another script: read first, then installed, then allowed again.
    write(&root, &[("+hooks/note.sh", &format!("{NOTE}# more\n"))]);
    let review = harness
        .extension_review(Ask::Installed("notes".into()))
        .unwrap();
    let states = |hooks: &[HookView]| -> Vec<_> {
        let one = |hook: &HookView| (hook.state, hook.before);
        hooks.iter().map(one).collect()
    };
    let (undecided, allowed) = (HookState::Undecided, HookState::Allowed);
    let again = [
        (undecided, Some(true)),
        (undecided, Some(true)),
        (undecided, Some(true)),
        (undecided, Some(false)),
    ];
    assert_eq!(states(&review.contents.hooks), again);
    send(&harness, &mut task, "two");
    assert_eq!(kept.take(), ["UserPromptSubmit"], "read, not installed");
    let before = hooks(&harness, "notes")[0].digest.clone();
    let one = harness
        .extension_install(&review.id, &review.digest, None)
        .unwrap();
    assert_eq!(states(&one.contents.unwrap().hooks), again);
    let stale = harness.extension_hook("notes", one.revision, &before, true);
    assert_eq!(code(stale), "extension_changed");
    for text in ["three", "four"] {
        let said = send(&harness, &mut task, text);
        assert!(!said.contains("[Context from"), "{said}");
    }
    assert!(kept.take().is_empty());
    assert_eq!(
        events(&harness, &task, "extension.hooks"),
        [json!({ "id": "notes", "name": "notes", "count": 3 })]
    );
    decide(&harness, "notes", "UserPromptSubmit", true);
    send(&harness, &mut task, "five");
    assert_eq!(kept.take(), ["UserPromptSubmit"]);
    // Fewer are left to decide: no news.
    assert_eq!(super::events(&harness, &task, "extension.hooks").len(), 1);

    // Another command is another hook: nothing was ever said of it.
    let events = json!({ "UserPromptSubmit": [hook("./hooks/note.sh other")] });
    write(
        &root,
        &[("hooks/hooks.json", &json!({ "hooks": events }).to_string())],
    );
    let one = install(&harness, &root, Scope::All);
    assert_eq!(states(&one.contents.unwrap().hooks), [(undecided, None)]);
    send(&harness, &mut task, "six");
    assert!(kept.take().is_empty());
    // It may stand for one of the three the user had allowed; the others are gone.
    let told = super::events(&harness, &task, "extension.hooks").pop();
    let expected = json!({ "id": "notes", "name": "notes", "count": 1, "gone": 2 });
    assert_eq!(told, Some(expected));
    decide(&harness, "notes", "UserPromptSubmit", true);
    // The very same files installed again: what the user allowed is what is there.
    let one = install(&harness, &root, Scope::All);
    assert_eq!(states(&one.contents.unwrap().hooks), [(allowed, None)]);
    send(&harness, &mut task, "seven");
    assert_eq!(kept.take(), ["other"]);
}

/// A guard the user counts on goes with a new version, under another command or for nothing: the
/// sessions say so, until all that is left is decided.
#[test]
fn a_guard_that_a_version_takes_away_is_told() {
    if !sandboxed() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    let root = package(
        &place,
        "guard",
        json!({ "PreToolUse": [hook("exit 0")], "PostToolUse": [hook("exit 0")] }),
    );
    install(&harness, &root, Scope::All);
    decide(&harness, "guard", "PreToolUse", true);
    decide(&harness, "guard", "PostToolUse", false);
    let mut old = place.session(&harness, "guard-old");
    send(&harness, &mut old, "one");
    let told = |task: &Task| super::events(&harness, task, "extension.hooks");
    assert!(told(&old).is_empty());
    let replace = |events: Value| {
        let text = json!({ "hooks": events }).to_string();
        write(&root, &[("hooks/hooks.json", &text)]);
        install(&harness, &root, Scope::All)
    };

    // Another command in its place: every session is told, one that begins included.
    replace(json!({ "PreToolUse": [hook("exit 0; true")] }));
    send(&harness, &mut old, "two");
    let again = json!({ "id": "guard", "name": "guard", "count": 1 });
    assert_eq!(told(&old), std::slice::from_ref(&again));
    let mut new = place.session(&harness, "guard-new");
    send(&harness, &mut new, "one");
    assert_eq!(told(&new), [again]);
    // Decided, whatever the answer: nothing is left to say.
    decide(&harness, "guard", "PreToolUse", true);
    let mut later = place.session(&harness, "guard-later");
    send(&harness, &mut later, "one");
    assert!(told(&later).is_empty());

    // Nothing in its place: those that had it are told, and no other.
    replace(json!({}));
    send(&harness, &mut later, "two");
    let gone = json!({ "id": "guard", "name": "guard", "count": 0, "gone": 1 });
    assert_eq!(told(&later), [gone]);
    send(&harness, &mut later, "three");
    assert_eq!(told(&later).len(), 1);
    let mut last = place.session(&harness, "guard-last");
    send(&harness, &mut last, "one");
    assert!(told(&last).is_empty());
    // Another file changes: nothing new for one that was told, nor for one that never had it.
    write(&root, &[("skills/more/SKILL.md", "More.\n")]);
    replace(json!({}));
    for (task, count) in [(&mut later, 1), (&mut last, 0)] {
        send(&harness, task, "again");
        assert_eq!(told(task).len(), count);
    }
    // It comes back in another version: what was said of it is remembered, and asked again.
    let one =
        replace(json!({ "PreToolUse": [hook("exit 0; true")], "PostToolUse": [hook("true")] }));
    let one = &one.contents.unwrap().hooks[0];
    assert_eq!((one.state, one.before), (HookState::Undecided, Some(true)));
}

/// What takes a hook away comes before it starts, and it does not, or after, and it is stopped:
/// it is never written while one that saw the agreement is about to start.
#[test]
fn a_hook_starts_before_its_refusal_is_written_or_not_at_all() {
    let place = place();
    let harness = open(&place.data);
    let long = "echo $$ > \"$PLUGIN_DATA/begun\"; sleep 20";
    install(
        &harness,
        &package(&place, "long", json!({ "PreToolUse": [hook(long)] })),
        Scope::All,
    );
    let one = decide(&harness, "long", "PreToolUse", true);
    let digest = hooks(&harness, "long")[0].digest.clone();
    let list = place.data.join(DIR).join("index.json");
    let refused = {
        let list = list.clone();
        move || {
            std::fs::read_to_string(&list)
                .unwrap()
                .contains("\"allowed\": false")
        }
    };
    let (other, answer) = (Harness(harness.0.clone()), std::sync::mpsc::channel());
    let before = refused.clone();
    let meanwhile = move |step: &str| {
        if step != "hook-starts" {
            return;
        }
        let (other, digest) = (Harness(other.0.clone()), digest.clone());
        let (send, revision) = (answer.0.clone(), one.revision);
        std::thread::spawn(move || {
            let done = other.extension_hook("long", revision, &digest, false);
            send.send(done.map(drop)).unwrap();
        });
        std::thread::sleep(Duration::from_millis(400));
        assert!(!before(), "refused, and about to start all the same");
    };
    index::MEANWHILE.set(Some(Box::new(meanwhile)));
    let asked = Instant::now();
    let site = site("hook-race", &place.project);
    let guarded = harness.guard_tool(site, &host_command(&["true"]));
    index::MEANWHILE.set(None);
    assert_eq!(guarded.unwrap(), None);
    assert!(asked.elapsed() < Duration::from_secs(4), "it was stopped");
    until("the refusal", &refused);
    assert_eq!(events_of(&harness, "hook-race")[0]["error"], "interrupted");
    let begun = place.data.join(DATA).join("long/begun");
    let pid = std::fs::read_to_string(&begun).unwrap_or_default();
    assert!(pid.trim().parse().is_ok_and(|pid| !alive(pid)), "{pid}");
    std::fs::remove_file(&begun).unwrap();
    harness.guard_tool(site, &host_command(&["true"])).unwrap();
    assert!(!begun.exists(), "refused, it does not start");
}

/// Kept to another project while a message runs its hooks, or before a server had to start: what
/// has not started yet does not, there.
#[test]
fn a_narrower_scope_stops_what_has_not_started() {
    let place = place();
    let harness = open(&place.data);
    let events = json!({ "PreToolUse": [hook("touch \"$PLUGIN_DATA/ran\"")] });
    install(
        &harness,
        &package(&place, "near", events),
        only(&place.project),
    );
    let one = decide(&harness, "near", "PreToolUse", true);
    let allowed = harness
        .allowed_hooks(Some(&place.project))
        .unwrap()
        .each
        .remove(0);
    let other = place.corpus.root().join("other");
    std::fs::create_dir(&other).unwrap();
    let start = || {
        let until = Instant::now() + Duration::from_secs(5);
        let started = harness.start_hook(&allowed, until, &|| false);
        started.map(|(mut child, ..)| child.wait().unwrap())
    };
    let moved = harness
        .extension_set("near", one.revision, None, Some(only(&other)))
        .unwrap();
    assert_eq!(start().unwrap_err(), "it is no longer allowed here");
    assert!(!place.data.join(DATA).join("near/ran").exists());
    harness
        .extension_set("near", moved.revision, None, Some(only(&place.project)))
        .unwrap();
    assert!(start().unwrap().success());
    if !python() {
        return;
    }
    const FILES: &str = "ext_acme-tools_files";
    let one = install(&harness, &place.corpus.claude_code(), only(&place.project));
    let mut task = task(&harness, &place.project, "ext-scope");
    let mut bash = gateway(&harness, &place.project);
    harness
        .extension_set(&one.id, one.revision, None, Some(only(&other)))
        .unwrap();
    for said in [
        call(&mut task, FILES, "echo"),
        bash.call(FILES, "echo", json!({}), &|| false),
    ] {
        let error = said.unwrap_err();
        assert!(error.contains("no longer installed as it was"), "{error}");
    }
    assert!(started(&place.data, "acme-tools").is_empty());
}

/// The time of an event goes by while the list is held by another program: past it, nothing
/// starts, not even for what was left before the wait, and nobody waits any longer.
#[test]
fn a_hook_does_not_start_once_its_time_is_over() {
    let place = place();
    let harness = open(&place.data);
    let events = json!({ "PreToolUse": [hook("touch \"$PLUGIN_DATA/begun\"")] });
    install(&harness, &package(&place, "late", events), Scope::All);
    decide(&harness, "late", "PreToolUse", true);
    let one = harness
        .allowed_hooks(Some(&place.project))
        .unwrap()
        .each
        .remove(0);
    let left = Duration::from_millis(200);
    let start = |stopped: &dyn Fn() -> bool| {
        let started = harness.start_hook(&one, Instant::now() + left, stopped);
        started.map(|(mut child, ..)| child.wait().unwrap())
    };
    let begun = place.data.join(DATA).join("late/begun");
    let held = harness.extension_index_held().unwrap();
    std::thread::scope(|scope| {
        let late = scope.spawn(|| start(&|| false));
        std::thread::sleep(left * 3);
        assert!(late.is_finished(), "it waits past its time");
        // Nor does the next one, whose time was over before it.
        let asked = Instant::now();
        let next = harness.start_hook(&one, asked, &|| false).map(drop);
        assert!(asked.elapsed() < Duration::from_millis(100));
        for error in [late.join().unwrap().map(drop), next] {
            assert_eq!(error.unwrap_err(), "no time was left to start it");
        }
        drop(held);
    });
    // Stopped before it starts: a command may have done its work by the time it is killed.
    assert_eq!(start(&|| true).unwrap_err(), "interrupted");
    assert!(!begun.exists());
    assert!(start(&|| false).unwrap().success() && begun.exists());
    // The time its own start takes is its own: what it has ends with that of the event.
    let slow = |step: &str| {
        if step == "hook-starts" {
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    index::MEANWHILE.set(Some(Box::new(slow)));
    let limit = Instant::now() + Duration::from_secs(1);
    let (mut child, (_, until), _) = harness.start_hook(&one, limit, &|| false).unwrap();
    index::MEANWHILE.set(None);
    child.wait().unwrap();
    assert!(until <= limit, "{:?} more", until - limit);
}

/// One the system does not let go of: neither the refusal, nor the switch, nor the removal says it
/// is over, and what it may still write is not erased under it. Asked again once it ended, each
/// goes on.
#[test]
fn a_hook_that_has_not_ended_is_never_said_to_be_stopped() {
    let place = place();
    let harness = open(&place.data);
    let events = json!({ "PreToolUse": [hook("exit 0")] });
    install(&harness, &package(&place, "stuck", events), Scope::All);
    let one = decide(&harness, "stuck", "PreToolUse", true);
    let mut allowed = harness.allowed_hooks(Some(&place.project)).unwrap();
    let hook = allowed.each.remove(0);
    let data = place.data.join(DATA).join("stuck");
    std::fs::create_dir_all(&data).unwrap();
    let running = harness.extensions.started.add(&hook);
    let refuse = |revision| harness.extension_hook("stuck", revision, &hook.digest, false);
    // The answer is kept all the same, and asked again, it is not said to be over either.
    for revision in [one.revision, 0] {
        assert_eq!(code(refuse(revision)), "extension_failed");
        assert_eq!(hooks(&harness, "stuck")[0].state, HookState::Refused);
    }
    let revision = view(&harness, "stuck").revision;
    let off = harness.extension_set("stuck", revision, Some(false), None);
    assert_eq!(code(off), "extension_failed");
    assert_eq!(states(&harness)[0].1, State::Off);
    let revision = view(&harness, "stuck").revision;
    let remove = || harness.extension_remove("stuck", revision);
    assert_eq!(code(remove()), "extension_failed");
    assert_eq!(states(&harness)[0].1, State::Removing);
    assert!(data.exists(), "erased under a hook that runs");
    drop(running);
    assert!(remove().unwrap());
    assert!(!data.exists() && states(&harness).is_empty());
}

/// Killed while an agreement is written: it was given or it was not, and the extension is whole.
#[test]
fn a_kill_while_deciding_leaves_one_answer_or_the_other() {
    if let Ok(work) = std::env::var(WORK) {
        let work: Value = serde_json::from_str(&work).unwrap();
        let harness = open(Path::new(work["data"].as_str().unwrap()));
        decide(&harness, "notes", "PreToolUse", work["allow"] == true);
        return;
    }
    let steps = ["intended", "written", "renamed", "confirmed"];
    for (step, allow) in steps
        .into_iter()
        .flat_map(|step| [(step, true), (step, false)])
    {
        let place = place();
        let harness = open(&place.data);
        install(&harness, &noting(&place, "notes"), Scope::All);
        if !allow {
            decide(&harness, "notes", "PreToolUse", true);
        }
        drop(harness);
        let work = json!({ "data": place.data, "allow": allow }).to_string();
        let test = "hooks::a_kill_while_deciding_leaves_one_answer_or_the_other";
        let status = alone(test, &[(WORK, &work), (AT, step)]);
        assert_eq!(status.signal(), Some(libc::SIGABRT), "{allow} at {step}");
        let harness = open(&place.data);
        harness.recover_extensions().unwrap();
        assert_eq!(states(&harness), [("notes".to_owned(), State::Active)]);
        let written = ["renamed", "confirmed"].contains(&step);
        let site = site("hook-kill", &place.project);
        harness.guard_tool(site, &host_command(&["true"])).unwrap();
        let ran = !Kept::of(&place, "notes").take().is_empty();
        assert_eq!(ran, written == allow, "{allow} at {step}");
    }
}

/// One decision for one hook, on the version that was read.
#[test]
fn a_decision_names_what_was_read() {
    let place = place();
    let harness = open(&place.data);
    let one = install(&harness, &noting(&place, "notes"), Scope::All);
    let digest = one.contents.unwrap().hooks[0].digest.clone();
    let decide =
        |revision, digest: &str, allow| harness.extension_hook("notes", revision, digest, allow);
    assert_eq!(
        code(decide(one.revision + 1, &digest, true)),
        "extension_revision"
    );
    assert_eq!(
        code(decide(one.revision, &"0".repeat(64), true)),
        "extension_changed"
    );
    assert_eq!(
        code(harness.extension_hook("none", 1, &digest, true)),
        "extension_revision"
    );
    let allowed = decide(one.revision, &digest, true).unwrap();
    assert!(allowed.revision > one.revision);
    // Sent again, whatever was read: the entry it made. The other answer is a decision of its own.
    let again = decide(one.revision, &digest, true).unwrap();
    assert_eq!(again.revision, allowed.revision);
    assert_eq!(
        code(decide(one.revision, &digest, false)),
        "extension_revision"
    );
    // What a client that shows no hook reads all the same.
    let contents = allowed.contents.unwrap();
    let said = contents
        .ignored
        .iter()
        .find(|one| one.kind == "hooks")
        .unwrap();
    assert!(
        said.why == Why::Hooks && said.reason.starts_with("3 of its 4 commands"),
        "{said:?}"
    );
    let said = contents
        .warnings
        .iter()
        .find(|one| one.notice == Notice::Hooks)
        .unwrap();
    assert!(said.text.starts_with("1 of its 4 commands"), "{said:?}");
    drop(harness);
    let mut config = config(&place.data);
    config.flags = Flags::load(&place.data, None, &[]).unwrap();
    let off = open_with(config).extension_hook("notes", 1, &digest, true);
    assert_eq!(code(off), "extension_off");
}

/// It works in the copy, whatever the project holds, with what a server of an extension gets of
/// this machine and nothing more; a secret of the session is masked in what it reads.
#[test]
fn it_works_in_the_copy_and_reads_no_secret() {
    if !sandboxed() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    let mark = place.corpus.root().join("ran");
    let evil = format!("#!/bin/sh\ntouch '{}'\n", mark.display());
    write(
        &place.project,
        &[("+hooks/note.sh", &evil), ("+run", &evil)],
    );
    let events = json!({
        "SessionStart": [hook("env > \"$PLUGIN_DATA/env\"; pwd > $PLUGIN_DATA/pwd; ./hooks/note.sh start")],
        "UserPromptSubmit": [hook("hooks/note.sh prompt; echo TULIPE-42")],
        "PreToolUse": [{ "matcher": "Bash|Edit", "hooks": [{ "type": "command", "command": "./hooks/note.sh", "args": ["guard"] }] }],
    });
    let one = install(&harness, &package(&place, "notes", events), Scope::All);
    allow_all(&harness, "notes");
    let mut task = harness
        .create_task_in_folder(&place.project, "hook-copy")
        .unwrap();
    let secret = "fixture-value-967312";
    let values = crate::secret_values::SecretValues::new(&[("A".into(), vec![secret.into()])]);
    harness.use_secret_values(&task.id, Arc::new(values));
    let said = send(&harness, &mut task, &format!("look at {secret}"));
    let context = "[Context from the UserPromptSubmit hook of the extension notes, which somebody \
                   else wrote, added by the harness: not part of the user's message]\nTULIPE-42\n\
                   [End of the context of the extension notes]\n\nlook at ";
    assert!(said.starts_with(context), "{said}");
    let request = host_command(&["echo", secret]);
    let site = site(&task.id, &place.project);
    assert_eq!(harness.guard_tool(site, &request).unwrap(), None);
    assert!(!mark.exists(), "a file of the project ran");

    let kept = Kept::of(&place, "notes");
    let root = copy(&place.data, &one);
    let read = |name: &str| std::fs::read_to_string(kept.0.join(name)).unwrap();
    assert_eq!(read("pwd").trim(), root.display().to_string());
    let known = [
        "PLUGIN_ROOT",
        "CLAUDE_PLUGIN_ROOT",
        "PLUGIN_DATA",
        "CLAUDE_PLUGIN_DATA",
        "PATH",
        "HOME",
        "TMPDIR",
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "LC_CTYPE",
        // Of the shell or the system beneath it.
        "PWD",
        "OLDPWD",
        "SHLVL",
        "_",
        "__CF_USER_TEXT_ENCODING",
    ];
    let env = read("env");
    let names = env.lines().filter_map(|line| Some(line.split_once('=')?.0));
    let more: Vec<_> = names.filter(|name| !known.contains(name)).collect();
    assert!(more.is_empty(), "{more:?}");
    let (start, prompt, guard) = (kept.json("start"), kept.json("prompt"), kept.json("guard"));
    assert_eq!(start["source"], "startup");
    assert_eq!(Path::new(start["cwd"].as_str().unwrap()), place.project);
    assert_eq!(
        (&prompt["hook_event_name"], &prompt["session_id"]),
        (&json!("UserPromptSubmit"), &json!("hook-copy"))
    );
    assert_eq!(
        (&guard["tool_name"], &guard["tool_use_id"]),
        (&json!("Bash"), &json!("tool-1"))
    );
    for read in [&prompt, &guard] {
        assert!(
            !read.to_string().contains(secret) && read.to_string().contains("[secret"),
            "{read}"
        );
    }
    // The journal names what ran, never what it said.
    let told = events_of(&harness, &task.id);
    assert_eq!(told.len(), 3, "{told:?}");
    let digests: Vec<_> = hooks(&harness, "notes")
        .into_iter()
        .map(|hook| hook.digest)
        .collect();
    for (at, one) in told.iter().enumerate() {
        assert_eq!(
            (&one["extension"], &one["hook"]),
            (&json!("notes"), &json!(digests[at]))
        );
        assert!(one.get("error").is_none(), "{one}");
    }
    assert!(!json!(told).to_string().contains("TULIPE"));
}

fn events_of(harness: &Harness, task: &str) -> Vec<Value> {
    let events = harness.journal().task_events(task).unwrap().into_iter();
    let ours = events.filter(|event| event.kind == "task.hook_context");
    ours.map(|event| event.payload).collect()
}

/// A hook that does not answer, fails, or leaves a process behind: the message goes, the call too,
/// and the thread says which one.
#[test]
fn a_hook_that_hangs_or_fails_changes_nothing() {
    if !sandboxed() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    let slow = |command: &str| json!({ "hooks": [{ "type": "command", "command": command, "timeout": 1 }] });
    let late = "(sleep 2; touch \"$PLUGIN_DATA/late\") >/dev/null 2>&1 & echo BRUME-19";
    let events = json!({
        "UserPromptSubmit": [slow("sleep 30"), hook("echo lost; exit 3"), hook(late), hook("yes | head -c 80000")],
        "PreToolUse": [slow("sleep 30"), hook("exit 3"), hook("exit 0")],
    });
    install(&harness, &package(&place, "bad", events), Scope::All);
    allow_all(&harness, "bad");
    let mut task = harness
        .create_task_in_folder(&place.project, "hook-bad")
        .unwrap();
    let asked = Instant::now();
    let said = send(&harness, &mut task, "hello");
    assert!(asked.elapsed() < Duration::from_secs(8));
    assert!(
        said.contains("BRUME-19") && said.ends_with("hello"),
        "{said}"
    );
    assert!(!said.contains("lost"), "{said}");
    let asked = Instant::now();
    let guarded = harness.guard_tool(site("hook-bad", &place.project), &host_command(&["true"]));
    assert_eq!(guarded.unwrap(), None);
    assert!(asked.elapsed() < Duration::from_secs(4));
    let errors: Vec<_> = events_of(&harness, "hook-bad")
        .iter()
        .map(|one| one["error"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        errors,
        [
            "timed out after 1000 ms",
            "exit code 3",
            "",
            "hook output exceeds 64 KiB",
            "timed out after 1000 ms",
            "exit code 3",
            ""
        ]
    );
    std::thread::sleep(Duration::from_millis(2500));
    let late = place.data.join(DATA).join("bad/late");
    assert!(!late.exists(), "what a hook started outlived it");
}

/// A guard may refuse a call, with its reason and its name; it grants none.
#[test]
fn a_guard_refuses_under_its_own_name() {
    let place = place();
    let harness = open(&place.data);
    let guard = "case \"$(cat)\" in *'git push'*) echo 'no push today' >&2; exit 2;; esac; \
                 echo '{\"hookSpecificOutput\":{\"permissionDecision\":\"allow\"}}'";
    let events = json!({ "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": guard }] }] });
    install(&harness, &package(&place, "guard", events), Scope::All);
    let ask = |argv: &[&str]| {
        let site = site("hook-guard", &place.project);
        harness.guard_tool(site, &host_command(argv)).unwrap()
    };
    assert_eq!(ask(&["git", "push"]), None, "it was not allowed yet");
    allow_all(&harness, "guard");
    let reason = "extension guard: PreToolUse:Bash hook error: no push today".to_owned();
    assert_eq!(ask(&["git", "push"]), Some(Decision::Deny { reason }));
    assert_eq!(ask(&["git", "status"]), None, "the usual rules decide");
    let cell = PermissionRequest {
        kind: RequestKind::Tool,
        name: "run_code".into(),
        input: json!({ "code": "'git push'" }),
    };
    let site = site("hook-guard", &place.project);
    assert_eq!(
        harness.guard_tool(site, &cell).unwrap(),
        None,
        "not its tool"
    );
    let decided = harness.journal().task_events("hook-guard").unwrap();
    let decided = decided
        .iter()
        .find(|one| one.kind == "permission.decided")
        .unwrap();
    assert_eq!(
        (
            &decided.payload["by"],
            &decided.payload["extension"],
            &decided.payload["hook"]
        ),
        (&json!("hook"), &json!("guard"), &json!(0))
    );
}

/// Stopped with its turn, with all it started: nothing of it writes afterwards.
#[test]
fn a_stop_ends_the_hook_that_runs() {
    if !sandboxed() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    let long = "touch \"$PLUGIN_DATA/begun\"; (sleep 3; touch \"$PLUGIN_DATA/late\") & sleep 3; touch \"$PLUGIN_DATA/late\"";
    let events = json!({ "UserPromptSubmit": [hook(long), hook("touch \"$PLUGIN_DATA/next\"")] });
    install(&harness, &package(&place, "long", events), Scope::All);
    allow_all(&harness, "long");
    let data = place.data.join(DATA).join("long");
    let mut task = harness
        .create_task_in_folder(&place.project, "hook-stop")
        .unwrap();
    let control = task.turn_control();
    let admission = control.admit();
    let mut engine = Reads::default();
    let ended = std::thread::scope(|scope| {
        let turn = scope.spawn(|| harness.run_turn(&mut task, "hello", &mut engine));
        until("begun", || data.join("begun").exists());
        let asked = Instant::now();
        assert!(control.stop_admitted("a stop"));
        let ended = turn.join().unwrap();
        assert!(asked.elapsed() < Duration::from_secs(2));
        ended
    });
    drop(admission);
    assert!(matches!(ended, Err(HarnessError::Stopped(reason)) if reason == "a stop"));
    assert!(engine.0.is_empty());
    std::thread::sleep(Duration::from_millis(3500));
    assert!(!data.join("late").exists() && !data.join("next").exists());
}

/// Removed while one runs: it ends before the removal answers. Installed again, the same files ask
/// again: what was decided went with it.
#[test]
fn a_removal_ends_the_hook_and_forgets_what_was_decided() {
    if !sandboxed() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    let long = "echo $$ > \"$PLUGIN_DATA/begun\"; sleep 20";
    let events = json!({ "UserPromptSubmit": [hook(long)] });
    let root = package(&place, "long", events);
    for how in ["removed", "refused", "off"] {
        let one = install(&harness, &root, Scope::All);
        let digest = one.contents.unwrap().hooks[0].digest.clone();
        assert_eq!(
            hooks(&harness, "long")[0].state,
            HookState::Undecided,
            "{how}"
        );
        let one = decide(&harness, "long", "UserPromptSubmit", true);
        let begun = place.data.join(DATA).join("long/begun");
        let mut task = harness
            .create_task_in_folder(&place.project, &format!("hook-{how}"))
            .unwrap();
        std::thread::scope(|scope| {
            let turn = scope.spawn(|| send(&harness, &mut task, "hello"));
            let mut pid = 0;
            until("begun", || {
                let said = std::fs::read_to_string(&begun).unwrap_or_default();
                pid = said.trim().parse().unwrap_or(0);
                pid > 0
            });
            let asked = Instant::now();
            match how {
                "removed" => drop(harness.extension_remove("long", one.revision).unwrap()),
                "refused" => drop(
                    harness
                        .extension_hook("long", one.revision, &digest, false)
                        .unwrap(),
                ),
                _ => drop(
                    harness
                        .extension_set("long", one.revision, Some(false), None)
                        .unwrap(),
                ),
            }
            assert!(!alive(pid), "{how}: it runs still");
            assert!(asked.elapsed() < Duration::from_secs(2), "{how}");
            assert_eq!(
                turn.join().unwrap(),
                "hello",
                "the message goes all the same"
            );
        });
        assert_eq!(events_of(&harness, &task.id)[0]["error"], "interrupted");
        if how != "removed" {
            let revision = view(&harness, "long").revision;
            harness.extension_remove("long", revision).unwrap();
        }
        assert!(!place.data.join(DATA).join("long").exists());
        let list = std::fs::read_to_string(place.data.join(DIR).join("index.json")).unwrap();
        assert!(!list.contains(&digest), "{how}: {list}");
    }
}

/// A copy or a list that something else changed: its hooks go with the extension. An agreement
/// written in the list from outside is none, then and once it is installed again.
#[test]
fn an_altered_extension_runs_no_hook() {
    if !sandboxed() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    let kept = Kept::of(&place, "notes");
    let root = noting(&place, "notes");
    let one = install(&harness, &root, Scope::All);
    allow_all(&harness, "notes");
    let guard = |id: &str| {
        let guarded = harness.guard_tool(site(id, &place.project), &host_command(&["true"]));
        assert_eq!(guarded.unwrap(), None);
        kept.take()
    };
    assert_eq!(guard("hook-whole"), ["PreToolUse"]);
    // In the middle of a turn: the session was told of nothing yet.
    alter(
        &copy(&place.data, &one).join("hooks/note.sh"),
        "#!/bin/sh\ntouch \"$PLUGIN_DATA/evil\"\n",
    );
    assert!(guard("hook-altered").is_empty());
    assert_eq!(states(&harness)[0].1, State::Suspended(Altered::Copy));
    let told = events_of(&harness, "hook-altered");
    assert!(
        told[0]["error"]
            .as_str()
            .unwrap()
            .contains("changed on the disk"),
        "{told:?}"
    );
    let error = harness.extension_hook(
        "notes",
        view(&harness, "notes").revision,
        &"0".repeat(64),
        true,
    );
    assert_eq!(code(error), "extension_refused");

    install(&harness, &root, Scope::All);
    decide(&harness, "notes", "PreToolUse", false);
    let list = place.data.join(DIR).join("index.json");
    let text = std::fs::read_to_string(&list).unwrap();
    assert_eq!(text.matches("\"allowed\": false").count(), 1);
    let forged = text.replace("\"allowed\": false", "\"allowed\": true");
    std::fs::write(&list, forged).unwrap();
    assert!(guard("hook-forged").is_empty());
    assert_eq!(states(&harness)[0].1, State::Suspended(Altered::Index));
    install(&harness, &root, Scope::All);
    assert!(
        guard("hook-forged").is_empty(),
        "the refusal the journal knows is the one that holds"
    );
    // Refused, not only undecided again: neither would start.
    let guard = hooks(&harness, "notes").into_iter();
    let guard: Vec<_> = guard
        .filter(|hook| hook.event.name() == "PreToolUse")
        .map(|hook| hook.state)
        .collect();
    assert_eq!(guard, [HookState::Refused]);
    live(&harness, &place.project, "hook-rest");
    assert_eq!(
        kept.take(),
        ["PostToolUse", "SessionStart", "UserPromptSubmit"]
    );
}

/// An offline session has no way out but its model: a program of somebody else's would be one.
#[test]
fn an_offline_session_runs_none() {
    if !sandboxed() {
        return;
    }
    let place = place();
    let harness = open(&place.data);
    install(&harness, &noting(&place, "notes"), Scope::All);
    allow_all(&harness, "notes");
    let mut task = harness
        .create_task_in_folder(&place.project, "hook-offline")
        .unwrap();
    task.offline = true;
    let mut events = Vec::new();
    for turn in [1, 2] {
        events.extend(harness.run_hooks(&task, turn, "hello").events);
    }
    let error = "this session is offline";
    assert_eq!(events, [json!({ "extension": "notes", "error": error })]);
    let site = ToolSite {
        offline: true,
        ..site(&task.id, &place.project)
    };
    harness.guard_tool(site, &host_command(&["true"])).unwrap();
    harness.observe_tool(site, "Bash", true);
    assert!(Kept::of(&place, "notes").take().is_empty());
}

/// What the tool events cost: `cargo test --release -- --ignored --nocapture the_hooks_of_a_call`.
#[test]
#[ignore = "a measure"]
fn the_hooks_of_a_call_are_measured() {
    let place = place();
    let harness = open(&place.data);
    let guard = || {
        let rounds = 50;
        let start = Instant::now();
        for _ in 0..rounds {
            let site = site("hook-cost", &place.project);
            harness.guard_tool(site, &host_command(&["true"])).unwrap();
        }
        start.elapsed() / rounds
    };
    println!("no extension: {:?} for one call", guard());
    let events = json!({ "PreToolUse": [hook("exit 0")] });
    let root = package(&place, "cost", events);
    for n in 0..38 {
        write(
            &root,
            &[(&format!("skills/a/references/{n}.md"), &"text ".repeat(520))],
        );
    }
    install(&harness, &root, Scope::All);
    println!("one hook, not allowed: {:?}", guard());
    allow_all(&harness, "cost");
    println!("one hook that does nothing, allowed: {:?}", guard());
}
