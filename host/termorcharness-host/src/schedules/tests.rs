use super::rule::{decide, latest_slot, Decision, Rule, Zone};
use super::*;
use chrono::{Duration as Span, LocalResult, NaiveDateTime, NaiveTime, TimeZone};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// Paris in 2026: UTC+1, UTC+2 from 29/03 01:00 UTC to 25/10 01:00 UTC.
struct Paris;

impl Paris {
    fn offset(at: DateTime<Utc>) -> Span {
        let summer = utc("2026-03-29T01:00:00Z")..utc("2026-10-25T01:00:00Z");
        Span::hours(if summer.contains(&at) { 2 } else { 1 })
    }
}

impl Zone for Paris {
    fn to_local(&self, at: DateTime<Utc>) -> NaiveDateTime {
        (at + Self::offset(at)).naive_utc()
    }

    fn resolve(&self, local: NaiveDateTime) -> LocalResult<DateTime<Utc>> {
        let found: Vec<_> = [1, 2]
            .into_iter()
            .map(|hours| Utc.from_utc_datetime(&(local - Span::hours(hours))))
            .filter(|at| self.to_local(*at) == local)
            .collect();
        match found.as_slice() {
            [] => LocalResult::None,
            [one] => LocalResult::Single(*one),
            [a, b, ..] => LocalResult::Ambiguous(*a.min(b), *a.max(b)),
        }
    }
}

fn utc(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

fn daily(times: &[&str]) -> Rule {
    Rule {
        times: times
            .iter()
            .map(|t| NaiveTime::parse_from_str(t, "%H:%M").unwrap())
            .collect(),
        days: [true; 7],
    }
}

#[derive(Default)]
struct Fake {
    started: RefCell<Vec<(String, Value)>>,
    events: RefCell<Vec<(String, Value)>>,
    working: RefCell<BTreeSet<String>>,
    known: RefCell<BTreeSet<String>>,
    fail: RefCell<Option<String>>,
    /// Set: the state file as the start found it on disk (the host dies right there).
    state_at_start: RefCell<Option<(PathBuf, Option<Vec<u8>>)>>,
    /// The start returns before the journal has `task.created`, as `Session::spawn` does.
    unjournaled: std::cell::Cell<bool>,
    progress: RefCell<Option<Progress>>,
    fail_record: RefCell<Option<String>>,
}

#[test]
fn a_reserved_update_keeps_the_due_slot_for_the_next_tick() {
    struct GatedPlace {
        host: HarnessHost,
        gate: Arc<crate::daemon::gate::Gate>,
    }
    impl Place for GatedPlace {
        fn host(&self) -> &HarnessHost {
            &self.host
        }
        fn start_task(&self, _: Value) -> Result<Value, String> {
            unreachable!()
        }
        fn tick(&self, run: &mut dyn FnMut()) {
            if let Ok(_work) = self.gate.enter() {
                run();
            }
        }
    }
    for restart in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        at_0230(dir.path());
        let fake = Fake::default();
        let mut scheduler =
            Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
        let gate = Arc::new(crate::daemon::gate::Gate::default());
        let place = GatedPlace {
            host: HarnessHost::unavailable("fixture"),
            gate: Arc::clone(&gate),
        };
        place.tick(&mut || scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z")));
        let held = gate.reserve(std::time::Duration::ZERO).unwrap();
        place.tick(&mut || scheduler.tick(&fake, &Utc, utc("2026-06-01T02:30:00Z")));
        assert_eq!(fake.starts(), 0);
        drop(held);
        if restart {
            scheduler =
                Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T02:31:00Z"));
        }
        place.tick(&mut || scheduler.tick(&fake, &Utc, utc("2026-06-01T02:31:00Z")));
        place.tick(&mut || scheduler.tick(&fake, &Utc, utc("2026-06-01T02:32:00Z")));
        assert_eq!(fake.starts(), 1, "restart={restart}");
        assert_eq!(state::read(dir.path()).unwrap()["nightly"].failures, 0);
    }
}

impl Runner for Fake {
    fn start(&self, launch: &Launch) -> Result<(), String> {
        if let Some(error) = self.fail.borrow().clone() {
            return Err(error);
        }
        if let Some((dir, seen)) = self.state_at_start.borrow_mut().as_mut() {
            *seen = std::fs::read(dir.join(STATE_FILE)).ok();
        }
        self.started
            .borrow_mut()
            .push((launch.task_id.to_owned(), json!(launch.schedule.mode)));
        if !self.unjournaled.get() {
            self.known.borrow_mut().insert(launch.task_id.to_owned());
        }
        Ok(())
    }

    fn working(&self, task_id: &str) -> bool {
        self.working.borrow().contains(task_id)
    }

    fn known(&self, task_id: &str) -> Result<bool, String> {
        Ok(self.known.borrow().contains(task_id))
    }

    fn progress(&self, task_id: &str) -> Progress {
        if let Some(progress) = self.progress.borrow().clone() {
            return progress;
        }
        if self.known.borrow().contains(task_id) {
            Progress::Ready
        } else {
            Progress::Uncertain("démarrage interrompu avant sa confirmation".into())
        }
    }

    fn record(&self, kind: &str, payload: Value) {
        self.events.borrow_mut().push((kind.to_owned(), payload));
    }

    fn record_once(&self, kind: &str, payload: Value) -> Result<(), String> {
        if self.fail_record.borrow().as_deref() == Some(kind) {
            return Err("journal indisponible".into());
        }
        if !self
            .events
            .borrow()
            .iter()
            .any(|(existing_kind, existing)| {
                existing_kind == kind
                    && existing["schedule"] == payload["schedule"]
                    && existing["taskId"] == payload["taskId"]
            })
        {
            self.record(kind, payload);
        }
        Ok(())
    }
}

#[test]
fn a_lifecycle_journal_failure_holds_the_run_until_recorded() {
    for failed_kind in ["schedule.admitted", "schedule.started"] {
        let dir = tempfile::tempdir().unwrap();
        at_0230(dir.path());
        let fake = Fake::default();
        *fake.fail_record.borrow_mut() = Some(failed_kind.into());
        let mut scheduler =
            Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
        scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
        scheduler.tick(&fake, &Utc, utc("2026-06-01T02:30:00Z"));
        assert_eq!(fake.starts(), 1);
        assert!(state::read(dir.path()).unwrap()["nightly"]
            .starting
            .is_some());
        drop(scheduler);
        let mut scheduler =
            Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T02:31:00Z"));
        scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
        assert_eq!(fake.starts(), 1);
        *fake.fail_record.borrow_mut() = None;
        scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
        assert_eq!(fake.starts(), 2);
        let kinds = fake.kinds();
        assert_eq!(
            kinds
                .iter()
                .filter(|kind| *kind == "schedule.admitted")
                .count(),
            2
        );
        assert_eq!(
            kinds
                .iter()
                .filter(|kind| *kind == "schedule.started")
                .count(),
            2
        );
    }
}

#[test]
fn a_terminal_journal_failure_keeps_the_schedule_blocked_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:30:00Z"));
    *fake.progress.borrow_mut() = Some(Progress::Finished("turn.finished".into()));
    *fake.fail_record.borrow_mut() = Some("schedule.finished".into());
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:31:00Z"));
    drop(scheduler);
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T02:32:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
    assert_eq!(fake.starts(), 1);
    *fake.fail_record.borrow_mut() = None;
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
    assert_eq!(fake.starts(), 2);
    assert_eq!(
        fake.kinds()
            .iter()
            .filter(|kind| *kind == "schedule.finished")
            .count(),
        2
    );
}

#[test]
fn an_async_start_failure_is_counted_once_only_after_its_event_is_durable() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    *fake.progress.borrow_mut() = Some(Progress::Starting);
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:30:00Z"));
    *fake.progress.borrow_mut() = Some(Progress::Failed("engine failed".into()));
    *fake.fail_record.borrow_mut() = Some("schedule.start_failed".into());
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:31:00Z"));
    assert_eq!(state::read(dir.path()).unwrap()["nightly"].failures, 0);
    drop(scheduler);
    *fake.fail_record.borrow_mut() = None;
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T02:32:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:33:00Z"));
    assert_eq!(state::read(dir.path()).unwrap()["nightly"].failures, 1);
    assert_eq!(
        fake.kinds()
            .iter()
            .filter(|kind| *kind == "schedule.start_failed")
            .count(),
        1
    );
}

impl Fake {
    fn kinds(&self) -> Vec<String> {
        self.events
            .borrow()
            .iter()
            .map(|(k, _)| k.clone())
            .collect()
    }

    fn reasons(&self) -> Vec<String> {
        self.events
            .borrow()
            .iter()
            .filter(|(k, _)| k == "schedule.skipped")
            .map(|(_, p)| p["reason"].as_str().unwrap().to_owned())
            .collect()
    }

    fn starts(&self) -> usize {
        self.started.borrow().len()
    }
}

fn entry(id: &str, rule: Value, mode: &str, project: &Path) -> Value {
    json!({
        "id": id,
        "enabled": true,
        "rule": rule,
        "project": project.display().to_string(),
        "prompt": "Relis les commits de la veille.",
        "engine": "codex",
        "mode": mode,
    })
}

fn write(dir: &Path, schedules: Vec<Value>) {
    std::fs::write(
        dir.join(SCHEDULES_FILE),
        serde_json::to_vec(&json!({ "schedules": schedules })).unwrap(),
    )
    .unwrap();
}

fn at_0230(dir: &Path) {
    write(
        dir,
        vec![entry("nightly", json!({ "times": ["02:30"] }), "auto", dir)],
    );
}

#[test]
fn a_malformed_file_schedules_nothing_and_says_it_once() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::default();
    let now = utc("2026-06-01T10:00:00Z");
    let project = dir.path();
    let bad = [
        json!("not an object"),
        json!({ "schedules": [entry("a", json!({ "times": ["25:00"] }), "auto", project)] }),
        json!({ "schedules": [entry("a", json!({ "times": ["7:30"] }), "auto", project)] }),
        json!({ "schedules": [entry("a", json!({ "times": ["07:30"], "everyMinutes": 60 }), "auto", project)] }),
        json!({ "schedules": [entry("a", json!({ "everyMinutes": 5 }), "auto", project)] }),
        json!({ "schedules": [entry("a", json!({ "times": ["07:30"], "days": ["lun"] }), "auto", project)] }),
        json!({ "schedules": [entry("a", json!({ "times": ["07:30"] }), "auto", project), entry("a", json!({ "times": ["08:30"] }), "auto", project)] }),
        json!({ "schedules": [entry("Bad id", json!({ "times": ["07:30"] }), "auto", project)] }),
        json!({ "schedules": [entry("a", json!({ "times": ["07:30"] }), "auto", Path::new("relative"))] }),
        json!({ "schedules": [], "webhook": "http://x" }),
    ];
    for body in bad {
        std::fs::write(dir.path().join(SCHEDULES_FILE), body.to_string()).unwrap();
        assert!(file::read(dir.path()).is_err(), "accepted {body}");
    }
    std::fs::write(dir.path().join(SCHEDULES_FILE), b"{ not json").unwrap();
    let mut scheduler = Scheduler::open(dir.path().to_path_buf(), &fake, now);
    scheduler.tick(&fake, &Utc, now);
    scheduler.tick(&fake, &Utc, now + Span::days(2));
    assert_eq!(fake.kinds(), ["schedules.refused"]);
    assert_eq!(fake.starts(), 0);
    assert!(!dir.path().join(STATE_FILE).exists());
}

#[test]
fn an_oversized_schedule_file_is_refused_before_any_entry_is_used() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let path = dir.path().join(SCHEDULES_FILE);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.resize(file::MAX_FILE_BYTES, b' ');
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(file::read(dir.path()).unwrap().len(), 1);

    bytes.push(b' ');
    std::fs::write(&path, &bytes).unwrap();
    assert!(file::read(dir.path()).unwrap_err().contains("4 Mio"));
    let view = file::view(dir.path());
    assert!(view.schedules.is_empty());
    assert!(view.reason.unwrap().contains("4 Mio"));

    file::save(dir.path(), &[]).unwrap();
    assert!(file::read(dir.path()).unwrap().is_empty());
    assert_eq!(
        std::fs::read(dir.path().join("schedules.json.illisible")).unwrap(),
        bytes
    );
}

#[test]
fn full_access_is_refused_when_the_file_is_read() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        vec![entry(
            "full",
            json!({ "times": ["02:30"] }),
            "full",
            dir.path(),
        )],
    );
    let reason = file::read(dir.path()).unwrap_err();
    assert!(reason.contains("full"), "{reason}");
    let fake = Fake::default();
    let now = utc("2026-06-01T00:00:00Z");
    let mut scheduler = Scheduler::open(dir.path().to_path_buf(), &fake, now);
    scheduler.tick(&fake, &Utc, now + Span::days(3));
    assert_eq!(fake.kinds(), ["schedules.refused"]);
    assert_eq!(fake.starts(), 0);
    // The modes it may ask for are taken as written.
    for mode in ["plan", "ask", "auto"] {
        write(
            dir.path(),
            vec![entry("m", json!({ "times": ["02:30"] }), mode, dir.path())],
        );
        assert_eq!(json!(file::read(dir.path()).unwrap()[0].mode), json!(mode));
    }
}

#[test]
fn a_missed_slot_fires_once_never_a_burst() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    let seen = utc("2026-06-01T12:00:00Z");
    let mut scheduler = Scheduler::open(dir.path().to_path_buf(), &fake, seen);
    // First seen after today's slot: nothing from before it fires.
    scheduler.tick(&fake, &Utc, seen);
    assert_eq!(fake.starts(), 0);
    // Asleep three days: one run on return, the latest slot.
    let back = utc("2026-06-04T18:00:00Z");
    scheduler.tick(&fake, &Utc, back);
    scheduler.tick(&fake, &Utc, back + Span::seconds(30));
    assert_eq!(
        fake.started.borrow().as_slice(),
        [(
            task_id("nightly", utc("2026-06-04T02:30:00Z")),
            json!("auto")
        )]
    );
    let fired = fake.events.borrow()[0].clone();
    assert_eq!(fired.0, "schedule.fired");
    assert_eq!(fired.1["schedule"], "nightly");
    assert_eq!(fired.1["lateSeconds"], 15 * 3600 + 30 * 60);
    // The next slot fires on time.
    scheduler.tick(&fake, &Utc, utc("2026-06-05T02:30:10Z"));
    assert_eq!(fake.starts(), 2);
}

#[test]
fn every_minutes_counts_from_midnight_on_the_days_given() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        vec![entry(
            "weekdays",
            json!({ "everyMinutes": 240, "days": ["mon", "tue", "wed", "thu", "fri"] }),
            "ask",
            dir.path(),
        )],
    );
    let rule = &file::read(dir.path()).unwrap()[0].rule;
    assert_eq!(rule.times.len(), 6);
    // Saturday 06/06/2026 at noon: the latest slot is Friday's 20:00.
    assert_eq!(
        latest_slot(rule, &Utc, utc("2026-06-06T12:00:00Z")),
        Some(utc("2026-06-05T20:00:00Z"))
    );
    assert_eq!(
        latest_slot(rule, &Utc, utc("2026-06-05T08:00:00Z")),
        Some(utc("2026-06-05T08:00:00Z"))
    );
}

#[test]
fn a_time_skipped_by_spring_forward_fires_once_after_the_gap() {
    // 02:30 does not exist in Paris on 29/03/2026: it fires at 03:00 local, 01:00 UTC.
    let rule = daily(&["02:30", "03:00"]);
    let anchor = utc("2026-03-28T12:00:00Z");
    assert_eq!(
        decide(&rule, &Paris, anchor, utc("2026-03-29T00:59:00Z")),
        Decision::Wait
    );
    let slot = utc("2026-03-29T01:00:00Z");
    assert_eq!(
        decide(&rule, &Paris, anchor, utc("2026-03-29T01:00:30Z")),
        Decision::Fire(slot)
    );
    // 02:30 and 03:00 are the same instant that night: once.
    assert_eq!(
        decide(&rule, &Paris, slot, utc("2026-03-29T05:00:00Z")),
        Decision::Wait
    );
    // The next day, local time again.
    assert_eq!(
        decide(&rule, &Paris, slot, utc("2026-03-30T00:31:00Z")),
        Decision::Fire(utc("2026-03-30T00:30:00Z"))
    );
}

#[test]
fn a_time_repeated_by_fall_back_fires_once() {
    // 02:30 happens twice in Paris on 25/10/2026: 00:30 and 01:30 UTC.
    let rule = daily(&["02:30"]);
    let anchor = utc("2026-10-24T12:00:00Z");
    let first = utc("2026-10-25T00:30:00Z");
    assert_eq!(
        decide(&rule, &Paris, anchor, utc("2026-10-25T00:30:05Z")),
        Decision::Fire(first)
    );
    assert_eq!(
        decide(&rule, &Paris, first, utc("2026-10-25T01:35:00Z")),
        Decision::Wait
    );
    assert_eq!(
        decide(&rule, &Paris, first, utc("2026-10-26T01:31:00Z")),
        Decision::Fire(utc("2026-10-26T01:30:00Z"))
    );
}

#[test]
fn a_clock_moved_back_never_fires_a_slot_again_and_a_far_one_starts_over() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:31:00Z"));
    assert_eq!(fake.starts(), 1);
    // Back an hour, then forward over the same slot: nothing.
    scheduler.tick(&fake, &Utc, utc("2026-06-01T01:31:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:32:00Z"));
    assert_eq!(fake.starts(), 1);
    // The state says a slot a year ahead: start over from now, nothing fires then.
    let wrong = utc("2027-06-01T02:30:00Z");
    let kept = scheduler.kept.get_mut("nightly").unwrap();
    kept.last_slot = Some(wrong);
    let now = utc("2026-06-01T03:00:00Z");
    scheduler.tick(&fake, &Utc, now);
    assert_eq!(fake.starts(), 1);
    assert_eq!(fake.reasons(), ["clock_reset"]);
    assert_eq!(scheduler.kept["nightly"].anchor(), now);
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
    assert_eq!(fake.starts(), 2);
}

#[test]
fn a_slot_whose_previous_run_still_works_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:30:00Z"));
    let first = task_id("nightly", utc("2026-06-01T02:30:00Z"));
    fake.working.borrow_mut().insert(first.clone());
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
    assert_eq!(fake.starts(), 1);
    assert_eq!(fake.reasons(), ["previous_running"]);
    let skipped = fake.events.borrow().last().unwrap().1.clone();
    assert_eq!(skipped["previousTask"], json!(first));
    // Skipped is handled: it does not start once the previous run ends.
    fake.working.borrow_mut().clear();
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:31:00Z"));
    assert_eq!(fake.starts(), 1);
    scheduler.tick(&fake, &Utc, utc("2026-06-03T02:30:00Z"));
    assert_eq!(fake.starts(), 2);
}

#[test]
fn pausing_and_resuming_preserves_the_running_occurrence() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:30:00Z"));
    fake.working
        .borrow_mut()
        .insert(task_id("nightly", utc("2026-06-01T02:30:00Z")));
    let mut schedule = entry("nightly", json!({"times":["02:30"]}), "auto", dir.path());
    schedule["enabled"] = json!(false);
    write(dir.path(), vec![schedule]);
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:31:00Z"));
    at_0230(dir.path());
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T02:32:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:32:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
    assert_eq!(fake.starts(), 1);
    assert_eq!(fake.reasons(), ["previous_running"]);
}

#[test]
fn a_restart_neither_replays_nor_loses_a_slot() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    let data = dir.path().to_path_buf();
    // Seen before the slot, then the host stops before it is due.
    let mut scheduler = Scheduler::open(data.clone(), &fake, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
    drop(scheduler);
    // Back after the due time: the slot fires once.
    let mut scheduler = Scheduler::open(data.clone(), &fake, utc("2026-06-01T09:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T09:00:00Z"));
    assert_eq!(fake.starts(), 1);
    drop(scheduler);
    // Restarted again: the state says it fired.
    let mut scheduler = Scheduler::open(data.clone(), &fake, utc("2026-06-01T09:05:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T09:05:00Z"));
    assert_eq!(fake.starts(), 1);
    drop(scheduler);

    // Started, then stopped before the state was written: the journal knows the task.
    let state = std::fs::read(data.join(STATE_FILE)).unwrap();
    let mut scheduler = Scheduler::open(data.clone(), &fake, utc("2026-06-02T02:30:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
    assert_eq!(fake.starts(), 2);
    std::fs::write(data.join(STATE_FILE), state).unwrap();
    let mut scheduler = Scheduler::open(data, &fake, utc("2026-06-02T02:31:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:31:00Z"));
    assert_eq!(fake.starts(), 2);
    assert_eq!(fake.reasons(), ["already_started"]);
}

/// The host dies inside the start: after `harness_start` returned, before the session
/// journaled `task.created` and before the state's last write. Its id never starts again.
#[test]
fn a_host_dying_in_a_start_never_starts_that_id_again() {
    for journaled in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        at_0230(dir.path());
        let data = dir.path().to_path_buf();
        let fake = Fake::default();
        *fake.state_at_start.borrow_mut() = Some((data.clone(), None));
        fake.unjournaled.set(!journaled);
        let mut scheduler = Scheduler::open(data.clone(), &fake, utc("2026-06-01T00:00:00Z"));
        scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
        scheduler.tick(&fake, &Utc, utc("2026-06-01T02:30:00Z"));
        assert_eq!(fake.starts(), 1);
        let task = task_id("nightly", utc("2026-06-01T02:30:00Z"));
        // The host dies there: the disk holds what it held during the start.
        drop(scheduler);
        let seen = fake.state_at_start.borrow_mut().take().unwrap().1.unwrap();
        let during: Value = serde_json::from_slice(&seen).unwrap();
        assert_eq!(
            during["schedules"]["nightly"]["starting"],
            json!(task),
            "marked first"
        );
        assert_eq!(
            during["schedules"]["nightly"]["lastSlot"],
            "2026-06-01T02:30:00Z"
        );
        std::fs::write(data.join(STATE_FILE), &seen).unwrap();

        // Back a minute later, then the next day: one start of that id in all.
        let mut scheduler = Scheduler::open(data.clone(), &fake, utc("2026-06-01T02:31:00Z"));
        scheduler.tick(&fake, &Utc, utc("2026-06-01T02:31:00Z"));
        assert_eq!(fake.starts(), 1, "journaled={journaled}");
        let uncertain: Vec<Value> = fake
            .events
            .borrow()
            .iter()
            .filter(|(k, _)| k == "schedule.start_uncertain")
            .map(|(_, p)| p.clone())
            .collect();
        match journaled {
            true => assert!(uncertain.is_empty()),
            false => {
                assert!(!uncertain.is_empty());
                assert_eq!(uncertain.last().unwrap()["taskId"], json!(task));
            }
        }
        let kept = state::read(&data).unwrap();
        if journaled {
            assert_eq!(kept["nightly"].starting, None, "settled on disk");
        } else {
            assert_eq!(kept["nightly"].starting.as_deref(), Some(task.as_str()));
            scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
            assert_eq!(fake.starts(), 1, "uncertain start blocks a new run");
            fake.known.borrow_mut().insert(task.clone());
        }
        scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
        assert_eq!(fake.starts(), 2, "the next slot fires as usual");
        assert_ne!(fake.started.borrow()[1].0, task);
    }
}

#[test]
fn a_started_run_with_unknown_outcome_blocks_even_after_schedule_edit() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:30:00Z"));
    assert_eq!(fake.starts(), 1);
    *fake.progress.borrow_mut() = Some(Progress::Uncertain("lost worker".into()));
    drop(scheduler);
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T03:00:00Z"));
    let mut edited = entry("nightly", json!({ "times": ["02:30"] }), "auto", dir.path());
    edited["prompt"] = json!("changed prompt");
    write(dir.path(), vec![edited]);
    // The window reads immediately, before the scheduler has seen the edit.
    // The unresolved occurrence must not disappear with the old digest.
    let view = file::view(dir.path());
    let run = view.schedules[0]
        .run
        .as_ref()
        .expect("unresolved occurrence stays visible");
    assert_eq!(run.start_reason.as_deref(), Some("lost worker"));
    assert_eq!(
        run.last_task.as_deref(),
        Some(fake.started.borrow()[0].0.as_str())
    );
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
    assert_eq!(fake.starts(), 1);
    assert_eq!(
        state::read(dir.path()).unwrap()["nightly"]
            .start_reason
            .as_deref(),
        Some("lost worker")
    );
    *fake.progress.borrow_mut() = Some(Progress::Finished("turn.finished".into()));
    scheduler.tick(&fake, &Utc, utc("2026-06-03T02:30:00Z"));
    assert_eq!(fake.starts(), 2);
}

#[test]
fn deleting_and_recreating_a_schedule_never_forgets_an_unresolved_occurrence() {
    for unjournaled in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        at_0230(dir.path());
        let fake = Fake::default();
        fake.unjournaled.set(unjournaled);
        let mut scheduler =
            Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
        scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
        scheduler.tick(&fake, &Utc, utc("2026-06-01T02:30:00Z"));
        assert_eq!(fake.starts(), 1);
        let original_task = fake.started.borrow()[0].0.clone();
        *fake.progress.borrow_mut() = Some(Progress::Uncertain("outcome unknown".into()));

        write(dir.path(), vec![]);
        scheduler.tick(&fake, &Utc, utc("2026-06-01T03:00:00Z"));
        let kept = state::read(dir.path()).unwrap();
        let unresolved = &kept["nightly"];
        assert_eq!(unresolved.start_reason.as_deref(), Some("outcome unknown"));
        assert!(
            unresolved.starting.as_deref() == Some(original_task.as_str())
                || unresolved.confirmed_task.as_deref() == Some(original_task.as_str())
        );
        drop(scheduler);

        at_0230(dir.path());
        let mut scheduler =
            Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-02T00:00:00Z"));
        scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
        assert_eq!(
            fake.starts(),
            1,
            "a recreated rule cannot replace an uncertain run"
        );
        *fake.progress.borrow_mut() = Some(Progress::Finished("turn.finished".into()));
        scheduler.tick(&fake, &Utc, utc("2026-06-03T02:30:00Z"));
        assert_eq!(
            fake.starts(),
            2,
            "a later slot can run once the original is reconciled"
        );
        assert_ne!(fake.started.borrow()[1].0, original_task);
        write(dir.path(), vec![]);
        scheduler.tick(&fake, &Utc, utc("2026-06-03T02:31:00Z"));
        assert!(
            !state::read(dir.path()).unwrap().contains_key("nightly"),
            "a settled deleted rule leaves no retained state"
        );
    }
}

#[test]
fn an_edited_schedule_shows_its_unresolved_admission_without_old_failure_counters() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let mut old = state::Kept::new("older-digest", utc("2026-06-01T00:00:00Z"));
    old.starting = Some("pending-task".into());
    old.start_reason = Some("admission inconnue".into());
    old.failures = 3;
    old.disabled = Some("old failure limit".into());
    state::write(dir.path(), &[("nightly".into(), old.clone())].into()).unwrap();
    let view = file::view(dir.path());
    let run = view.schedules[0].run.as_ref().unwrap();
    assert_eq!(run.starting.as_deref(), Some("pending-task"));
    assert_eq!(run.start_reason.as_deref(), Some("admission inconnue"));
    assert_eq!(run.failures, 0);
    assert_eq!(run.disabled, None);

    old.starting = None;
    old.start_reason = None;
    state::write(dir.path(), &[("nightly".into(), old)].into()).unwrap();
    assert!(file::view(dir.path()).schedules[0].run.is_none());
}

/// Without the mark on disk, nothing starts: a restart could not tell it happened.
#[test]
fn a_start_whose_mark_cannot_be_written_does_not_happen() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
    std::fs::remove_file(dir.path().join(STATE_FILE)).unwrap();
    // A folder where the state file goes: every write of it fails.
    std::fs::create_dir(dir.path().join(STATE_FILE)).unwrap();
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:30:00Z"));
    assert_eq!(fake.starts(), 0);
    assert_eq!(fake.reasons(), ["start_failed"]);
    let event = fake.events.borrow().last().unwrap().1.clone();
    assert!(
        event["error"].as_str().unwrap().contains(STATE_FILE),
        "{event}"
    );
}

#[test]
fn a_corrupt_state_is_set_aside_and_blocks_until_a_verified_state_is_restored() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        vec![entry(
            "often",
            json!({ "everyMinutes": 15 }),
            "auto",
            dir.path(),
        )],
    );
    std::fs::write(
        dir.path().join(STATE_FILE),
        b"{\"version\": 1, \"schedules\": [",
    )
    .unwrap();
    let fake = Fake::default();
    let now = utc("2026-06-01T10:07:00Z");
    let mut scheduler = Scheduler::open(dir.path().to_path_buf(), &fake, now);
    scheduler.tick(&fake, &Utc, now);
    assert_eq!(fake.kinds(), ["schedules.state_refused"]);
    assert_eq!(fake.starts(), 0);
    assert!(dir.path().join("schedules-state.json.illisible").exists());
    scheduler.tick(&fake, &Utc, utc("2026-06-01T10:15:00Z"));
    assert_eq!(fake.starts(), 0);
    drop(scheduler);
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T10:16:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T10:30:00Z"));
    assert_eq!(fake.starts(), 0, "restart does not clear the hold");
    assert!(state::problem(dir.path()).is_some());
    state::write(dir.path(), &BTreeMap::new()).unwrap();
    scheduler.tick(&fake, &Utc, utc("2026-06-01T10:31:00Z"));
    assert!(state::problem(dir.path()).is_none());
    scheduler.tick(&fake, &Utc, utc("2026-06-01T10:45:00Z"));
    assert_eq!(fake.starts(), 1);
    assert!(state::read(dir.path()).unwrap().contains_key("often"));
}

#[test]
fn a_second_corrupt_state_never_overwrites_the_previous_backup() {
    let dir = tempfile::tempdir().unwrap();
    let backup = dir.path().join("schedules-state.json.illisible");
    let state_file = dir.path().join(STATE_FILE);
    std::fs::write(&backup, "first").unwrap();
    std::fs::write(&state_file, "second").unwrap();
    assert!(state::read(dir.path()).is_err());
    assert_eq!(std::fs::read_to_string(backup).unwrap(), "first");
    assert_eq!(std::fs::read_to_string(state_file).unwrap(), "second");
}

#[test]
fn asynchronous_start_failures_count_until_the_schedule_is_disabled() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
    for day in 1..=3 {
        *fake.progress.borrow_mut() = Some(Progress::Starting);
        let slot = utc(&format!("2026-06-0{day}T02:30:00Z"));
        scheduler.tick(&fake, &Utc, slot);
        assert_eq!(fake.starts(), day as usize);
        let admitted = state::read(dir.path()).unwrap();
        assert_eq!(admitted["nightly"].failures, day - 1);
        assert!(admitted["nightly"].starting.is_some());
        *fake.progress.borrow_mut() = Some(Progress::Failed("engine unavailable".into()));
        scheduler.tick(&fake, &Utc, slot + Span::seconds(30));
        let settled = state::read(dir.path()).unwrap();
        assert_eq!(settled["nightly"].failures, day);
        assert!(settled["nightly"].starting.is_none());
    }
    assert!(state::read(dir.path()).unwrap()["nightly"]
        .disabled
        .is_some());
    assert_eq!(
        fake.kinds()
            .iter()
            .filter(|kind| *kind == "schedule.start_failed")
            .count(),
        3
    );
    scheduler.tick(&fake, &Utc, utc("2026-06-04T02:30:00Z"));
    assert_eq!(fake.starts(), 3);
}

#[test]
fn a_confirmed_start_resets_failures_and_its_completion_is_recorded_once() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T00:00:00Z"));
    *fake.progress.borrow_mut() = Some(Progress::Starting);
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:30:00Z"));
    *fake.progress.borrow_mut() = Some(Progress::Failed("failed".into()));
    scheduler.tick(&fake, &Utc, utc("2026-06-01T02:31:00Z"));
    assert_eq!(state::read(dir.path()).unwrap()["nightly"].failures, 1);
    *fake.progress.borrow_mut() = Some(Progress::Starting);
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:30:00Z"));
    assert_eq!(state::read(dir.path()).unwrap()["nightly"].failures, 1);
    *fake.progress.borrow_mut() = Some(Progress::Finished("turn.finished".into()));
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:31:00Z"));
    scheduler.tick(&fake, &Utc, utc("2026-06-02T02:32:00Z"));
    assert_eq!(state::read(dir.path()).unwrap()["nightly"].failures, 0);
    assert_eq!(
        fake.kinds()
            .iter()
            .filter(|kind| *kind == "schedule.finished")
            .count(),
        1
    );
}

#[test]
fn an_edited_entry_starts_over_and_a_disabled_one_stays_quiet() {
    let dir = tempfile::tempdir().unwrap();
    at_0230(dir.path());
    let fake = Fake::default();
    *fake.fail.borrow_mut() = Some("moteur absent".into());
    let mut scheduler =
        Scheduler::open(dir.path().to_path_buf(), &fake, utc("2026-06-01T00:00:00Z"));
    for day in 1..=5 {
        scheduler.tick(&fake, &Utc, utc(&format!("2026-06-0{day}T02:30:00Z")));
    }
    assert_eq!(
        fake.kinds(),
        [
            "schedule.skipped",
            "schedule.start_failed",
            "schedule.skipped",
            "schedule.start_failed",
            "schedule.skipped",
            "schedule.start_failed",
            "schedule.disabled"
        ]
    );
    assert_eq!(fake.reasons(), ["start_failed"; 3]);
    // Turned off and on again: re-armed from now, the past slot does not fire.
    *fake.fail.borrow_mut() = None;
    let mut off = entry("nightly", json!({ "times": ["02:30"] }), "auto", dir.path());
    off["enabled"] = json!(false);
    write(dir.path(), vec![off]);
    scheduler.tick(&fake, &Utc, utc("2026-06-05T09:00:00Z"));
    at_0230(dir.path());
    scheduler.tick(&fake, &Utc, utc("2026-06-05T09:01:00Z"));
    assert_eq!(fake.starts(), 0);
    scheduler.tick(&fake, &Utc, utc("2026-06-06T02:30:00Z"));
    assert_eq!(fake.starts(), 1);
}

fn host_with_flag(data: &Path, on: bool) -> HarnessHost {
    std::fs::create_dir_all(data).unwrap();
    std::fs::write(
        data.join(termorcharness_core::flags::FLAGS_FILE),
        json!({ "schedules": on }).to_string(),
    )
    .unwrap();
    HarnessHost::open(data.to_path_buf())
}

#[test]
fn real_runner_reads_durable_start_and_completion_events() {
    let dir = tempfile::tempdir().unwrap();
    let host = host_with_flag(&dir.path().join("data"), true);
    let journal = host.ready_ref().unwrap().harness.journal();
    let runner = HostRunner(&host);
    assert!(matches!(
        runner.progress("unconfirmed"),
        Progress::Uncertain(_)
    ));
    journal
        .append("failed", None, "session.start_failed", json!({}))
        .unwrap();
    assert!(matches!(runner.progress("failed"), Progress::Failed(_)));
    journal
        .append("ready", None, "session.engine_ready", json!({}))
        .unwrap();
    assert!(matches!(runner.progress("ready"), Progress::Uncertain(_)));
    journal
        .append("ready", Some(1), "turn.started", json!({}))
        .unwrap();
    journal
        .append("ready", Some(1), "turn.finished", json!({}))
        .unwrap();
    assert_eq!(
        runner.progress("ready"),
        Progress::Finished("turn.finished".into())
    );
}

#[test]
fn an_unknown_project_folder_fails_through_the_start_path_and_disables_the_schedule() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let host = host_with_flag(&data, true);
    host.ready_ref().unwrap();
    let gone = dir.path().join("gone");
    write(
        &data,
        vec![entry("lost", json!({ "times": ["02:30"] }), "auto", &gone)],
    );
    let runner = HostRunner(&host);
    let mut scheduler = Scheduler::open(data.clone(), &runner, utc("2026-06-01T00:00:00Z"));
    scheduler.tick(&runner, &Utc, utc("2026-06-01T00:00:00Z"));
    for day in 1..=4 {
        scheduler.tick(&runner, &Utc, utc(&format!("2026-06-0{day}T02:30:00Z")));
    }
    let journal = host.journal(50, None, None, None).unwrap();
    let kinds: Vec<&str> = journal.iter().rev().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "schedule.skipped",
            "schedule.start_failed",
            "schedule.skipped",
            "schedule.start_failed",
            "schedule.skipped",
            "schedule.start_failed",
            "schedule.disabled"
        ]
    );
    assert!(journal.iter().all(|e| e.task_id.is_empty()));
    let first = journal.last().unwrap();
    assert_eq!(first.payload["reason"], "start_failed");
    assert_eq!(
        first.payload["taskId"],
        json!(task_id("lost", utc("2026-06-01T02:30:00Z")))
    );
    assert!(host.sessions().unwrap().is_empty());
    let kept = state::read(&data).unwrap();
    assert!(kept["lost"].disabled.is_some());
}

#[test]
fn flag_off_starts_no_loop_and_reads_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let host = Arc::new(host_with_flag(&data, false));
    // A file that would be refused, and journaled, if anything read it.
    std::fs::write(data.join(SCHEDULES_FILE), b"{ not json").unwrap();
    assert!(!spawn(Arc::clone(&host)));
    assert!(!spawn(Arc::new(HarnessHost::unavailable("fermé"))));
    std::thread::sleep(Duration::from_millis(50));
    assert!(host.journal(10, None, None, None).unwrap().is_empty());
    assert!(!data.join(STATE_FILE).exists());
}

#[test]
fn flag_on_starts_the_loop_which_says_why_a_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let host = Arc::new(host_with_flag(&data, true));
    std::fs::write(data.join(SCHEDULES_FILE), b"{ not json").unwrap();
    assert!(spawn(Arc::clone(&host)));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let journal = host.journal(10, None, None, None).unwrap();
        if journal.iter().any(|e| e.kind == "schedules.refused") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no refusal journaled");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_launch_is_a_harness_start_the_window_could_have_sent() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let host = host_with_flag(&data, true);
    let mut asked = entry("shape", json!({ "times": ["02:30"] }), "auto", &project);
    asked["instance"] = json!("codex-absent");
    asked["model"] = json!("gpt-5.5");
    write(&data, vec![asked]);
    let schedule = &file::read(&data).unwrap()[0];
    let task = task_id("shape", utc("2026-06-01T02:30:00Z"));
    let error = HostRunner(&host)
        .start(&Launch {
            task_id: &task,
            schedule,
        })
        .unwrap_err();
    // Refused further on than the reading of its fields: an instance that does not
    // exist is never replaced, and nothing started.
    assert!(error.contains("codex-absent"), "{error}");
    assert!(host.sessions().unwrap().is_empty());
}
