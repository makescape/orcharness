//! The same hooks for a session another harness runs (orcharness-bash): what the Kernel starts for
//! it, and that nothing it refuses its own sessions is given to that one.
use super::*;

const SESSION: &str = "bash-1";

fn at<'a>(project: &'a Path, turn: u32, moment: Moment<'a>) -> EventElsewhere<'a> {
    EventElsewhere {
        session: SESSION,
        turn,
        folder: Some(project),
        cwd: project,
        offline: false,
        moment,
    }
}

const MESSAGE: Moment = Moment::Message { prompt: "hello" };
const BEFORE: Moment = Moment::Before {
    id: "bash-1-1",
    command: "git push origin main",
    description: "Push",
};
const AFTER: Moment = Moment::After {
    id: "bash-1-1",
    ended: Ended::Failed,
};

fn run(harness: &Harness, event: EventElsewhere<'_>) -> HooksElsewhere {
    harness.hooks_elsewhere(event, &|| false).unwrap()
}

/// Every event of a turn, and what the hooks said of each.
fn turn(harness: &Harness, project: &Path) -> Vec<Value> {
    turn_in(harness, project, Some(project), false)
}

fn turn_in(harness: &Harness, cwd: &Path, folder: Option<&Path>, offline: bool) -> Vec<Value> {
    let moments = [MESSAGE, BEFORE, AFTER].into_iter();
    let events = moments.map(|moment| EventElsewhere {
        folder,
        offline,
        ..at(cwd, 1, moment)
    });
    events
        .flat_map(|event| run(harness, event).events)
        .collect()
}

/// Each hook at its event, with what it reads in a session of the Kernel; one refused, or not
/// decided, leaves nothing.
#[test]
fn a_session_of_another_harness_runs_the_same_hooks() {
    let place = place();
    let harness = open(&place.data);
    let kept = Kept::of(&place, "notes");
    install(&harness, &noting(&place, "notes"), only(&place.project));
    let there = |turn| {
        let there = harness.hooks_there(SESSION, turn, Some(&place.project), false, None);
        let there = there.unwrap();
        (there.allowed, there.due, there.commands)
    };
    // A command asks all the same: an answer given during the turn holds from the next one on.
    assert_eq!(there(1), (0, false, true));
    assert!(turn(&harness, &place.project).is_empty() && kept.take().is_empty());

    decide(&harness, "notes", "SessionStart", false);
    for event in ["UserPromptSubmit", "PreToolUse", "PostToolUse"] {
        decide(&harness, "notes", event, true);
    }
    assert_eq!(there(1), (3, true, true));
    run(&harness, at(&place.project, 1, MESSAGE));
    let read = kept.json("UserPromptSubmit");
    assert_eq!(
        read,
        json!({ "hook_event_name": "UserPromptSubmit", "session_id": SESSION,
            "cwd": place.project, "prompt": "hello" })
    );
    run(&harness, at(&place.project, 1, BEFORE));
    let base = json!({ "hook_event_name": "PreToolUse", "session_id": SESSION,
        "cwd": place.project, "tool_name": "Bash", "tool_use_id": "bash-1-1" });
    let mut before = base.clone();
    before["tool_input"] = json!({ "command": "git push origin main", "description": "Push" });
    assert_eq!(kept.json("PreToolUse"), before);
    run(&harness, at(&place.project, 1, AFTER));
    let mut after = base;
    after["hook_event_name"] = json!("PostToolUse");
    after["status"] = json!("failed");
    assert_eq!(kept.json("PostToolUse"), after);
    let names = ["PostToolUse", "PreToolUse", "UserPromptSubmit"];
    assert_eq!(kept.take(), names, "the refused one never ran");

    decide(&harness, "notes", "SessionStart", true);
    run(&harness, at(&place.project, 2, MESSAGE));
    assert_eq!(kept.take(), ["UserPromptSubmit"], "the first message only");
    run(&harness, at(&place.project, 1, MESSAGE));
    assert_eq!(kept.take(), ["SessionStart", "UserPromptSubmit"]);
}

/// What keeps a hook from running in a session of the Kernel keeps it from the other harness.
#[test]
fn another_harness_gets_nothing_the_kernel_refuses_its_own() {
    for why in [
        "off",
        "removed",
        "altered",
        "elsewhere",
        "offline",
        "no project",
    ] {
        let place = place();
        let harness = open(&place.data);
        let kept = Kept::of(&place, "notes");
        let one = install(&harness, &noting(&place, "notes"), only(&place.project));
        allow_all(&harness, "notes");
        assert_eq!(turn(&harness, &place.project).len(), 4, "{why}");
        assert_eq!(kept.take(), EVENTS, "{why}");
        let other = place.corpus.root().join("other");
        std::fs::create_dir(&other).unwrap();
        let revision = view(&harness, "notes").revision;
        let mut folder = Some(place.project.as_path());
        match why {
            "off" => drop(
                harness
                    .extension_set("notes", revision, Some(false), None)
                    .unwrap(),
            ),
            "removed" => assert!(harness.extension_remove("notes", revision).unwrap()),
            "altered" => alter(&copy(&place.data, &one).join("hooks/note.sh"), NOTE.trim()),
            "elsewhere" => {
                let scope = Some(only(&other));
                drop(
                    harness
                        .extension_set("notes", revision, None, scope)
                        .unwrap(),
                );
            }
            "no project" => folder = None,
            _ => {}
        }
        let said = turn_in(&harness, &place.project, folder, why == "offline");
        let errors: Vec<_> = said.iter().map(|one| one["error"].clone()).collect();
        let told = match why {
            "offline" => vec![json!("this session is offline")],
            "altered" => vec![json!("it changed on the disk: install it again")],
            _ => vec![],
        };
        assert_eq!(errors, told, "{why}");
        assert!(kept.take().is_empty(), "{why}");
        let there = harness.hooks_there(SESSION, 2, folder, why == "offline", None);
        let there = there.unwrap();
        assert!(!there.commands, "{why}");
        assert_eq!(there.allowed, if why == "offline" { 4 } else { 0 }, "{why}");
    }
}

/// A guard refuses a command with the words of the Kernel; one that fails refuses nothing, and
/// says so. One written for the cells of the Kernel alone is not for that harness, and the sheet
/// says it.
#[test]
fn a_guard_of_another_harness_refuses_in_the_same_words() {
    let place = place();
    let harness = open(&place.data);
    let guard = "case \"$(cat)\" in *'git push'*) echo 'no push today' >&2; exit 2;; esac";
    let on = |matcher: &str, command: &str| json!({ "matcher": matcher, "hooks": [{ "type": "command", "command": command }] });
    let events = json!({ "PreToolUse": [on("run_code", "exit 2"), on("Bash", "exit 3"), on("Bash|run_code", guard)] });
    install(&harness, &package(&place, "guard", events), Scope::All);
    let reasons: Vec<_> = hooks(&harness, "guard")
        .iter()
        .map(|hook| hook.kernel_only.is_some())
        .collect();
    assert_eq!(reasons, [true, false, false]);
    allow_all(&harness, "guard");
    let there = harness.hooks_there(SESSION, 2, Some(&place.project), false, None);
    let there = there.unwrap();
    assert_eq!((there.allowed, there.due, there.commands), (2, false, true));

    let gave = run(&harness, at(&place.project, 1, BEFORE));
    let own = harness.guard_tool(
        site("hook-guard", &place.project),
        &host_command(&["git", "push"]),
    );
    let Some(Decision::Deny { reason }) = own.unwrap() else {
        panic!("the Kernel's own session is refused");
    };
    let by = gave.refused.unwrap();
    assert_eq!(
        (by.extension.as_str(), by.hook, &by.reason),
        ("guard", 2, &reason)
    );
    assert_eq!(gave.events[0]["error"], "exit code 3");
    assert_eq!(gave.events[1]["decision"], "deny");
    let free = Moment::Before {
        id: "bash-1-2",
        command: "git status",
        description: "",
    };
    assert!(run(&harness, at(&place.project, 1, free)).refused.is_none());
}

#[test]
fn bash_has_no_news_of_a_guard_for_cells_alone() {
    let place = place();
    let harness = open(&place.data);
    let mut guard = hook("true");
    guard["matcher"] = json!("run_code");
    let root = package(&place, "guard", json!({ "PreToolUse": [guard] }));
    install(&harness, &root, Scope::All);
    allow_all(&harness, "guard");
    let check = |heard: Option<&str>| {
        let there = harness.hooks_there(SESSION, 2, Some(&place.project), false, heard);
        let there = there.unwrap();
        assert_eq!(there.allowed, 0);
        assert!(there.lapsed.is_empty(), "{:?}", there.lapsed);
        there.answer.unwrap()
    };
    let first = check(None);
    write(&root, &[("more", "a new version")]);
    install(&harness, &root, Scope::All);
    let next = check(Some(&first));
    // An unrelated Bash hook cannot replace a guard this session never had.
    let hooks = json!({ "hooks": { "PreToolUse": [hook("echo new")] } });
    write(&root, &[("hooks/hooks.json", &hooks.to_string())]);
    install(&harness, &root, Scope::All);
    check(Some(&next));
}

/// A new version asks again, and each session is told once of what no longer runs.
#[test]
fn a_session_of_another_harness_is_told_once_that_a_hook_changed() {
    let place = place();
    let harness = open(&place.data);
    let kept = Kept::of(&place, "notes");
    let root = noting(&place, "notes");
    install(&harness, &root, Scope::All);
    allow_all(&harness, "notes");
    let heard = std::cell::RefCell::new(None::<String>);
    let told = |session: &str| {
        let kept = heard.take();
        let there = harness.hooks_there(session, 2, Some(&place.project), false, kept.as_deref());
        let there = there.unwrap();
        heard.replace(there.answer);
        there.lapsed
    };
    assert!(told(SESSION).is_empty());
    write(&root, &[("+hooks/note.sh", &format!("{NOTE}# more\n"))]);
    install(&harness, &root, Scope::All);
    let said = [json!({ "id": "notes", "name": "notes", "count": 4 })];
    assert_eq!(told(SESSION), said);
    assert!(told(SESSION).is_empty(), "once");
    let fresh = harness.hooks_there(SESSION, 1, Some(&place.project), false, None);
    assert_eq!(fresh.unwrap().lapsed, said, "the name was reused");
    assert_eq!(told("bash-2"), said, "another session has not heard it");
    assert!(turn(&harness, &place.project).is_empty() && kept.take().is_empty());
}

#[test]
fn a_missing_close_cannot_keep_every_session_forever() {
    let place = place();
    let harness = open(&place.data);
    let limit = crate::harness::extensions::elsewhere::NOTICES_KEPT;
    let root = package(&place, "guard", json!({ "PreToolUse": [hook("true")] }));
    install(&harness, &root, Scope::All);
    harness.hooks_there(SESSION, 1, None, false, None).unwrap();
    allow_all(&harness, "guard");
    harness
        .guard_tool(site(SESSION, &place.project), &host_command(&["true"]))
        .unwrap();
    assert_eq!(run(&harness, at(&place.project, 1, BEFORE)).events.len(), 1);
    for n in 1..=limit {
        harness
            .hooks_there(&n.to_string(), 1, None, false, None)
            .unwrap();
    }
    let told = harness.extensions.elsewhere.lock().unwrap();
    assert_eq!(told.len(), limit);
    assert!(told.contains_key(&limit.to_string()));
    assert!(!told.contains_key(SESSION));
    assert_eq!(harness.extensions.take_ran(SESSION).len(), 1, "Kernel");
    assert!(harness.extensions.ran.lock().unwrap().is_empty(), "Bash");
}

/// An answer nobody kept is given again, and what ran meanwhile is known all the same.
#[test]
fn a_session_of_another_harness_hears_again_what_it_missed() {
    let place = place();
    let harness = open(&place.data);
    let root = noting(&place, "notes");
    install(&harness, &root, Scope::All);
    allow_all(&harness, "notes");
    let told = |heard: Option<&str>| {
        let there = harness.hooks_there(SESSION, 2, Some(&place.project), false, heard);
        let there = there.unwrap();
        (there.answer.unwrap(), there.lapsed)
    };
    assert!(told(None).1.is_empty());
    // Its guards are gone from the new version. The answer that said they ran was not heard either.
    let events = json!({ "UserPromptSubmit": [hook("true")] });
    write(
        &root,
        &[("+hooks/hooks.json", &json!({ "hooks": events }).to_string())],
    );
    install(&harness, &root, Scope::All);
    let (_, news) = told(None);
    assert_eq!(news.len(), 1, "{news:?}");
    assert_eq!(news[0]["gone"], 3, "{news:?}");
    assert_eq!(told(None).1, news, "nobody heard it");
    let (kept, again) = told(Some("the answer of another Kernel"));
    assert_eq!(again, news);
    assert!(told(Some(&kept)).1.is_empty(), "heard once");
    assert!(told(None).1.is_empty());
}

/// A question that comes late is answered to nobody: what it says is not confirmed by the harness
/// that kept another answer.
#[test]
fn an_answer_that_was_kept_confirms_no_other() {
    let place = place();
    let harness = open(&place.data);
    let root = noting(&place, "notes");
    install(&harness, &root, Scope::All);
    allow_all(&harness, "notes");
    let told = |heard: Option<&str>| {
        let there = harness.hooks_there(SESSION, 2, Some(&place.project), false, heard);
        let there = there.unwrap();
        (there.answer.unwrap(), there.lapsed)
    };
    // Kept by Bash.
    let (kept, none) = told(None);
    assert!(none.is_empty());
    // The late one, which Bash no longer waits for.
    write(&root, &[("+hooks/note.sh", &format!("{NOTE}# more\n"))]);
    install(&harness, &root, Scope::All);
    let (_, news) = told(None);
    assert_eq!(news.len(), 1);
    // The next one confirms what was kept, not that.
    assert_eq!(told(Some(&kept)).1, news);
}

/// A guard allowed during a turn ran in this session: its session is told when a new version no
/// longer has it.
#[test]
fn a_guard_allowed_during_a_turn_is_missed_when_it_goes() {
    let place = place();
    let harness = open(&place.data);
    let root = package(&place, "guard", json!({ "PreToolUse": [hook("true")] }));
    install(&harness, &root, Scope::All);
    let told = |heard: Option<&str>| {
        let there = harness.hooks_there(SESSION, 2, Some(&place.project), false, heard);
        let there = there.unwrap();
        (there.answer.unwrap(), there.lapsed)
    };
    let (kept, none) = told(None);
    assert!(none.is_empty());
    allow_all(&harness, "guard");
    assert_eq!(run(&harness, at(&place.project, 2, BEFORE)).events.len(), 1);
    // Neither harness can consume the other's pending guard under the same ID.
    assert!(harness.extensions.take_ran(SESSION).is_empty());
    harness
        .guard_tool(site(SESSION, &place.project), &host_command(&["true"]))
        .unwrap();
    write(&root, &[("+hooks/hooks.json", r#"{ "hooks": {} }"#)]);
    install(&harness, &root, Scope::All);
    let (_, news) = told(Some(&kept));
    assert!(news.len() == 1 && news[0]["gone"] == 1, "{news:?}");
    // Not heard, then heard.
    let (kept, again) = told(Some(&kept));
    assert_eq!(again, news);
    assert!(told(Some(&kept)).1.is_empty(), "once");
    assert_eq!(harness.extensions.take_ran(SESSION).len(), 1, "Kernel");
}

/// So is a session of the Kernel.
#[test]
fn a_guard_allowed_during_a_turn_of_the_kernel_is_missed_too() {
    let place = place();
    let harness = open(&place.data);
    let root = package(&place, "guard", json!({ "PreToolUse": [hook("true")] }));
    install(&harness, &root, Scope::All);
    let mut task = harness
        .create_task_in_folder(&place.project, "own")
        .unwrap();
    send(&harness, &mut task, "one");
    harness
        .hooks_there(&task.id, 1, Some(&place.project), false, None)
        .unwrap();
    allow_all(&harness, "guard");
    let request = host_command(&["true"]);
    harness
        .guard_tool(site(&task.id, &place.project), &request)
        .unwrap();
    // A new session of Bash with the same name clears nothing of the Kernel's.
    harness
        .hooks_there(&task.id, 1, Some(&place.project), false, None)
        .unwrap();
    write(&root, &[("+hooks/hooks.json", r#"{ "hooks": {} }"#)]);
    install(&harness, &root, Scope::All);
    send(&harness, &mut task, "two");
    let events = harness.journal().task_events(&task.id).unwrap();
    let told: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "extension.hooks")
        .collect();
    assert!(told.len() == 1 && told[0].payload["gone"] == 1, "{told:?}");
}

/// The time of the list counts in that of a command: who waits for the answer gave it one time for
/// both.
#[test]
fn the_time_of_a_command_starts_before_the_list_is_read() {
    let place = place();
    let harness = open(&place.data);
    let events = json!({ "PreToolUse": [hook("sleep 20")] });
    install(&harness, &package(&place, "slow", events), Scope::All);
    allow_all(&harness, "slow");
    let list = std::fs::File::open(place.data.join("extensions/index.lock")).unwrap();
    list.lock().unwrap();
    let asked = Instant::now();
    let gave = std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            drop(list);
        });
        run(&harness, at(&place.project, 1, BEFORE))
    });
    let took = asked.elapsed();
    assert!(took < Duration::from_millis(6500), "{took:?}");
    assert!(took > Duration::from_secs(3) && !gave.stopped, "{took:?}");
    assert_eq!(gave.events.len(), 1);
    assert!(gave.events[0]["error"].is_string(), "{:?}", gave.events);
}

/// A command that still runs is said so, not to have succeeded.
#[test]
fn a_hook_reads_that_a_command_still_runs() {
    let place = place();
    let harness = open(&place.data);
    let events = json!({ "PostToolUse": [hook("cat > \"$PLUGIN_DATA/read\"")] });
    install(&harness, &package(&place, "after", events), Scope::All);
    allow_all(&harness, "after");
    for (ended, status) in [
        (Ended::Completed, "completed"),
        (Ended::Failed, "failed"),
        (Ended::Background, "background"),
    ] {
        let id = "bash-1-1";
        run(&harness, at(&place.project, 1, Moment::After { id, ended }));
        let read = std::fs::read_to_string(place.data.join(DATA).join("after/read")).unwrap();
        let read: Value = serde_json::from_str(&read).unwrap();
        assert_eq!(read["status"], status);
    }
}

/// Stopped by the harness that asked: the process ends, with what it started.
#[test]
fn a_stop_of_another_harness_ends_the_hook() {
    let place = place();
    let harness = open(&place.data);
    let long = "touch \"$PLUGIN_DATA/begun\"; (sleep 2; touch \"$PLUGIN_DATA/late\") & sleep 2; touch \"$PLUGIN_DATA/late\"";
    let events = json!({ "UserPromptSubmit": [hook(long)], "PreToolUse": [hook(long)] });
    install(&harness, &package(&place, "long", events), Scope::All);
    allow_all(&harness, "long");
    let data = place.data.join(DATA).join("long");
    for moment in [MESSAGE, BEFORE] {
        let _ = std::fs::remove_file(data.join("begun"));
        let asked = Instant::now();
        let stopped = || data.join("begun").exists();
        let gave = harness.hooks_elsewhere(at(&place.project, 1, moment), &stopped);
        assert!(gave.unwrap().stopped && asked.elapsed() < Duration::from_secs(2));
    }
    std::thread::sleep(Duration::from_millis(2300));
    assert!(!data.join("late").exists());
}
