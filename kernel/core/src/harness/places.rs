//! Places of the engines (DEV-ESC-32): at most `HarnessConfig::max_agents[engine]`
//! turns of that engine run at once, whatever their task. A turn without a free
//! place waits in line (`turn.queued`, then `turn.placed`), first come first served,
//! instead of starting; an interruption takes it out of the line (`turn.failed`,
//! `reason: interrupted`). Never a silent failure.
//!
//! A place is held for a turn, cards waiting for the human included, and given back
//! at its end: an idle session holds none. A coordinator lends its place while it
//! waits for its workers (`wait`), which may need it. Sub-agents take none: they run
//! inside the turn of their task, which holds one.
//!
//! The limits may change while the harness runs ([`Harness::set_engine_limit`],
//! DEV-ESC-45): a turn already running keeps its place, those in line take the new
//! ones in their order.
use super::{Harness, HarnessError, Task};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, VecDeque};
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Between two looks at the interruption of a turn in line.
const POLL: Duration = Duration::from_millis(200);

/// One engine's places now, for the « Exécution et file » screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnginePlaces {
    /// Engine registry ID to which this capacity applies.
    pub engine: String,
    /// `None`: no limit.
    pub limit: Option<usize>,
    /// The tasks whose turn holds a place.
    pub running: Vec<String>,
    /// The turns waiting for one, first first.
    pub queued: Vec<QueuedTurn>,
}

/// A turn in line: its task, and since when (milliseconds since the Unix epoch).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedTurn {
    /// Task whose turn is waiting for engine capacity.
    pub task: String,
    /// Unix milliseconds when the turn entered the queue.
    pub since_ms: i64,
}

#[derive(Default)]
struct State {
    limits: BTreeMap<String, usize>,
    /// (engine, task) of each turn holding a place.
    held: Vec<(String, String)>,
    /// (engine, task) of each turn waiting, in order of arrival, with its arrival.
    line: VecDeque<((String, String), i64)>,
}

impl State {
    fn free(&self, engine: &str) -> bool {
        let held = self.held.iter().filter(|(e, _)| e == engine).count();
        self.limits.get(engine).is_none_or(|limit| held < *limit)
    }

    fn first_waiting(&self, engine: &str) -> Option<&(String, String)> {
        self.line
            .iter()
            .map(|(entry, _)| entry)
            .find(|(e, _)| e == engine)
    }

    fn take(&mut self, engine: &str, task: &str) -> Result<(), (usize, usize)> {
        if self.first_waiting(engine).is_none() && self.free(engine) {
            self.held.push((engine.to_owned(), task.to_owned()));
            return Ok(());
        }
        let running = self.held.iter().filter(|(e, _)| e == engine).count();
        Err((running, self.limits.get(engine).copied().unwrap_or(0)))
    }

    fn leave(&mut self, me: &(String, String)) {
        self.line.retain(|(entry, _)| entry != me);
    }
}

pub(super) struct Places {
    state: Mutex<State>,
    freed: Condvar,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

impl Places {
    pub(super) fn new(limits: BTreeMap<String, usize>) -> Self {
        Self {
            state: Mutex::new(State {
                limits,
                ..State::default()
            }),
            freed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A new limit for `engine`, `None` for none: the turns in line that now have a
    /// place take it, in their order; a running turn keeps its place over a lower one.
    pub(super) fn set_limit(&self, engine: &str, limit: Option<usize>) {
        let mut state = self.lock();
        match limit {
            Some(limit) => state.limits.insert(engine.to_owned(), limit),
            None => state.limits.remove(engine),
        };
        self.freed.notify_all();
    }

    /// A place for `task` now, unless the engine's are all taken or others wait
    /// before it: then `(running, limit)`.
    pub(super) fn try_take(&self, engine: &str, task: &str) -> Result<(), (usize, usize)> {
        self.lock().take(engine, task)
    }

    /// [`Self::try_take`], in line at once without a place: whoever learns that the turn waits
    /// finds it in the line. Then [`Self::wait_in_line`], or [`Self::leave_line`].
    fn take_or_join(&self, engine: &str, task: &str) -> Result<(), (usize, usize)> {
        let mut state = self.lock();
        state.take(engine, task).inspect_err(|_| {
            state
                .line
                .push_back(((engine.to_owned(), task.to_owned()), now_ms()));
        })
    }

    fn leave_line(&self, engine: &str, task: &str) {
        self.lock().leave(&(engine.to_owned(), task.to_owned()));
        self.freed.notify_all();
    }

    /// Waits in line for a place; `false` when `stop` is set first, out of the line.
    #[cfg(test)]
    pub(super) fn wait_take(&self, engine: &str, task: &str, stop: &AtomicBool) -> bool {
        self.wait_take_until(engine, task, None, || stop.load(Ordering::SeqCst))
    }

    fn wait_take_until(
        &self,
        engine: &str,
        task: &str,
        deadline: Option<Instant>,
        stop: impl Fn() -> bool,
    ) -> bool {
        let me = (engine.to_owned(), task.to_owned());
        self.lock().line.push_back((me, now_ms()));
        self.wait_in_line(engine, task, deadline, stop)
    }

    /// The wait of a turn already in line.
    fn wait_in_line(
        &self,
        engine: &str,
        task: &str,
        deadline: Option<Instant>,
        stop: impl Fn() -> bool,
    ) -> bool {
        let me = (engine.to_owned(), task.to_owned());
        let mut state = self.lock();
        loop {
            if deadline.is_some() && stop() {
                state.leave(&me);
                self.freed.notify_all();
                return false;
            }
            let first = state.first_waiting(engine) == Some(&me);
            if first && state.free(engine) {
                state.leave(&me);
                state.held.push(me);
                // The next in line may have a place too.
                self.freed.notify_all();
                return true;
            }
            if stop() || deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                state.leave(&me);
                self.freed.notify_all();
                return false;
            }
            state = self
                .freed
                .wait_timeout(
                    state,
                    deadline.map_or(POLL, |d| {
                        POLL.min(d.saturating_duration_since(Instant::now()))
                    }),
                )
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }

    /// Takes a place over the limit: a coordinator back from `wait` after an
    /// interruption ends its turn rather than wait again.
    #[cfg(feature = "orchestration")]
    fn force_take(&self, engine: &str, task: &str) {
        self.lock().held.push((engine.to_owned(), task.to_owned()));
    }

    /// Gives back the place of `task`, if it holds one; returns its engine.
    pub(super) fn give_back(&self, task: &str) -> Option<String> {
        let mut state = self.lock();
        let at = state.held.iter().position(|(_, t)| t == task)?;
        let (engine, _) = state.held.remove(at);
        self.freed.notify_all();
        Some(engine)
    }

    pub(super) fn view(&self) -> Vec<EnginePlaces> {
        let state = self.lock();
        let mut engines: Vec<&str> = state.limits.keys().map(String::as_str).collect();
        let lined = state.line.iter().map(|(entry, _)| entry);
        for (engine, _) in state.held.iter().chain(lined) {
            if !engines.contains(&engine.as_str()) {
                engines.push(engine);
            }
        }
        engines
            .into_iter()
            .map(|engine| EnginePlaces {
                engine: engine.to_owned(),
                limit: state.limits.get(engine).copied(),
                running: state
                    .held
                    .iter()
                    .filter(|(e, _)| e == engine)
                    .map(|(_, task)| task.clone())
                    .collect(),
                queued: state
                    .line
                    .iter()
                    .filter(|((e, _), _)| e == engine)
                    .map(|((_, task), since_ms)| QueuedTurn {
                        task: task.clone(),
                        since_ms: *since_ms,
                    })
                    .collect(),
            })
            .collect()
    }
}

/// The place of a turn, given back when the turn ends, whichever way.
pub(super) struct Place<'a> {
    places: &'a Places,
    task: String,
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.places.give_back(&self.task);
    }
}

impl Harness {
    pub(super) fn take_side_question_place(
        &self,
        task_id: &str,
        engine: &str,
    ) -> Result<Place<'_>, String> {
        let id = format!("side-question:{task_id}");
        let mut state = self.places.lock();
        if state.held.iter().any(|(_, task)| task == &id) {
            return Err("a side question is already running for this task".into());
        }
        if state.first_waiting(engine).is_some() || !state.free(engine) {
            return Err(format!("no free place for a side question on {engine}"));
        }
        state.held.push((engine.to_owned(), id.clone()));
        Ok(Place {
            places: &self.places,
            task: id,
        })
    }

    pub(super) fn with_rlm_place<T>(
        &self,
        task: &str,
        engine: &str,
        id: &str,
        deadline: &super::AgentDeadline,
        run: impl FnOnce() -> T,
    ) -> (Option<T>, bool) {
        let parent = self.places.give_back(task);
        let ready = self
            .places
            .wait_take_until(engine, id, Some(deadline.at), || {
                deadline.remaining().is_err()
            });
        let output = if ready {
            let _place = Place {
                places: &self.places,
                task: id.into(),
            };
            deadline.remaining().ok().map(|_| run())
        } else {
            None
        };
        let restored = parent.is_none_or(|parent| {
            self.places.try_take(&parent, task).is_ok()
                || self
                    .places
                    .wait_take_until(&parent, task, Some(deadline.at), || {
                        deadline.remaining().is_err()
                    })
        });
        (output, restored)
    }

    /// The places of each engine now: limits, running turns and turns in line.
    pub fn engine_places(&self) -> Vec<EnginePlaces> {
        self.places.view()
    }

    /// Changes the limit of `engine` (registry id) while the harness runs; `None`: no
    /// limit. A turn in line that now has a place starts; a running turn is never
    /// stopped by a lower one. Zero would leave a line that never moves: refused.
    pub fn set_engine_limit(&self, engine: &str, limit: Option<usize>) -> Result<(), HarnessError> {
        if limit == Some(0) {
            return Err(HarnessError::InvalidBudget(format!(
                "a place limit for {engine} is at least 1"
            )));
        }
        self.places.set_limit(engine, limit);
        Ok(())
    }

    /// A place for the running turn of `task` on `engine` (registry id), journaled
    /// when it had to wait. An interruption (`agents_stop`) or a stop of the turn
    /// (close, delete) while in line fails the turn.
    pub(super) fn take_place(
        &self,
        task: &Task,
        turn: u32,
        engine: &str,
    ) -> Result<Place<'_>, HarnessError> {
        let place = || Place {
            places: &self.places,
            task: task.id.clone(),
        };
        let (running, limit) = match self.places.take_or_join(engine, &task.id) {
            Ok(()) => return Ok(place()),
            Err(full) => full,
        };
        // An interruption of an earlier turn does not count; one from now on does.
        let stop = task.agents_stop();
        stop.store(false, Ordering::SeqCst);
        self.record(
            &task.id,
            Some(turn),
            "turn.queued",
            json!({ "engine": engine, "limit": limit, "running": running }),
        )
        .inspect_err(|_| self.places.leave_line(engine, &task.id))?;
        let stopped = || stop.load(Ordering::SeqCst) || task.turn_control.stopped().is_some();
        if !self.places.wait_in_line(engine, &task.id, None, stopped) {
            return Err(match task.turn_control.stopped() {
                Some(reason) => HarnessError::Stopped(reason),
                None => HarnessError::Queued(engine.to_owned()),
            });
        }
        let taken = place();
        self.record(
            &task.id,
            Some(turn),
            "turn.placed",
            json!({ "engine": engine, "limit": limit }),
        )?;
        Ok(taken)
    }

    /// Lends the place of `task`'s turn while it waits for its workers, which may need
    /// it; `None` when it holds none. Taken back by [`Self::take_back_place`].
    #[cfg(feature = "orchestration")]
    pub(super) fn lend_place(&self, task: &Task) -> Option<String> {
        self.places.give_back(&task.id)
    }

    /// Back in line for the place lent; interrupted or stopped, it takes it over the
    /// limit rather than wait: its turn then ends.
    #[cfg(feature = "orchestration")]
    pub(super) fn take_back_place(&self, task: &Task, engine: Option<String>) {
        let Some(engine) = engine else { return };
        // `turn_control` too: an interruption that came while `wait` cleared `agents_stop`
        // ends the wait, and must not leave this line waiting without limit.
        let stopped = || {
            task.agents_stop.load(Ordering::SeqCst)
                || task.turn_control.interrupted()
                || task.turn_control.stopped().is_some()
        };
        if !self
            .places
            .wait_take_until(&engine, &task.id, None, stopped)
        {
            self.places.force_take(&engine, &task.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn places(limit: usize) -> Arc<Places> {
        Arc::new(Places::new(BTreeMap::from([("codex".into(), limit)])))
    }

    /// The user interrupts `wait` after it cleared `agents_stop`: the interruption reaches
    /// only the turn control. Taking the lent place back must not queue behind a task
    /// that holds it: the turn takes it over the limit and ends.
    #[cfg(feature = "orchestration")]
    #[test]
    fn an_interrupted_wait_takes_its_lent_place_back_at_once() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README"), "x\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);
        let mut config = crate::harness::HarnessConfig::new(dir.path().join("data"));
        config.max_agents = BTreeMap::from([("codex".into(), 1)]);
        let harness = Harness::open(
            config,
            Arc::new(crate::permissions::StaticApprover(
                crate::permissions::Decision::Allow,
            )),
            Arc::new(crate::harness::NullSink),
        )
        .unwrap();
        let task = harness.create_task(&repo, "co", "HEAD").unwrap();
        harness.places.try_take("codex", "co").unwrap();
        let lent = harness.lend_place(&task);
        assert_eq!(lent.as_deref(), Some("codex"));
        harness.places.try_take("codex", "other").unwrap();
        task.turn_control.interrupt();
        let (done, back) = std::sync::mpsc::channel::<()>();
        let places = &harness.places;
        let queued = std::thread::scope(|scope| {
            // Frees the place after a while if the turn queued for it, so the test ends.
            let rescue = scope.spawn(move || {
                let queued = back.recv_timeout(Duration::from_secs(5)).is_err();
                if queued {
                    places.give_back("other");
                }
                queued
            });
            harness.take_back_place(&task, lent);
            let _ = done.send(());
            rescue.join().unwrap()
        });
        assert!(!queued, "the interrupted turn queued for its place");
        harness.close_task(task).unwrap();
    }

    #[test]
    fn a_deadline_wait_times_out_and_removes_its_fifo_entry() {
        let places = places(1);
        places.try_take("codex", "busy").unwrap();
        let deadline = Instant::now() + Duration::from_millis(30);
        assert!(!places.wait_take_until("codex", "worker", Some(deadline), || false));
        assert!(Instant::now() >= deadline);
        assert!(places.view()[0].queued.is_empty());
        assert_eq!(places.view()[0].running, ["busy"]);
        places.give_back("busy");
        assert!(places.wait_take_until("codex", "worker", Some(Instant::now()), || false));
        assert_eq!(places.view()[0].running, ["worker"]);
    }

    #[test]
    fn a_turn_without_a_place_is_in_line_before_it_is_told() {
        let places = places(1);
        assert_eq!(places.take_or_join("codex", "a"), Ok(()));
        assert_eq!(places.take_or_join("codex", "b"), Err((1, 1)));
        assert_eq!(places.view()[0].queued[0].task, "b");
        // Told or not, it keeps its turn, and leaves the line when nothing can be told.
        places.give_back("a");
        assert_eq!(places.try_take("codex", "c"), Err((0, 1)));
        assert!(places.wait_in_line("codex", "b", None, || false));
        assert_eq!(places.view()[0].running, ["b"]);
        assert_eq!(places.take_or_join("codex", "c"), Err((1, 1)));
        places.leave_line("codex", "c");
        assert!(places.view()[0].queued.is_empty());
    }

    #[test]
    fn an_engine_without_a_limit_always_has_a_place() {
        let places = places(1);
        for task in ["a", "b", "c"] {
            assert_eq!(places.try_take("claude", task), Ok(()));
        }
        assert_eq!(places.view()[1].running.len(), 3);
    }

    #[test]
    fn beyond_the_limit_a_turn_waits_in_line_first_come_first_served() {
        let places = places(1);
        assert_eq!(places.try_take("codex", "a"), Ok(()));
        assert_eq!(places.try_take("codex", "b"), Err((1, 1)));
        let stop = Arc::new(AtomicBool::new(false));
        let waiter = |task: &'static str| {
            let (places, stop) = (Arc::clone(&places), Arc::clone(&stop));
            std::thread::spawn(move || places.wait_take("codex", task, &stop))
        };
        let b = waiter("b");
        while places.view()[0].queued.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let c = waiter("c");
        while places.view()[0].queued.len() < 2 {
            std::thread::sleep(Duration::from_millis(5));
        }
        // A newcomer does not pass those in line.
        assert!(places.try_take("codex", "d").is_err());
        assert_eq!(places.give_back("a").as_deref(), Some("codex"));
        assert!(b.join().unwrap());
        assert_eq!(places.view()[0].running, vec!["b".to_owned()]);
        let view = places.view();
        let queued: Vec<&str> = view[0].queued.iter().map(|q| q.task.as_str()).collect();
        assert_eq!(queued, ["c"]);
        assert!(view[0].queued[0].since_ms > 0);
        places.give_back("b");
        assert!(c.join().unwrap());
    }

    #[test]
    fn an_interrupted_turn_leaves_the_line() {
        let places = places(1);
        places.try_take("codex", "a").unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let waiting = {
            let (places, stop) = (Arc::clone(&places), Arc::clone(&stop));
            std::thread::spawn(move || places.wait_take("codex", "b", &stop))
        };
        while places.view()[0].queued.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        stop.store(true, Ordering::SeqCst);
        assert!(!waiting.join().unwrap());
        assert!(places.view()[0].queued.is_empty());
        assert_eq!(places.view()[0].running, vec!["a".to_owned()]);
    }

    #[test]
    fn a_new_limit_applies_to_the_line_at_once_and_never_stops_a_running_turn() {
        let places = places(1);
        places.try_take("codex", "a").unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let waiting = {
            let (places, stop) = (Arc::clone(&places), Arc::clone(&stop));
            std::thread::spawn(move || places.wait_take("codex", "b", &stop))
        };
        while places.view()[0].queued.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Raised: b takes the new place, a keeps its own.
        places.set_limit("codex", Some(2));
        assert!(waiting.join().unwrap());
        assert_eq!(places.view()[0].limit, Some(2));
        assert_eq!(places.view()[0].running, ["a", "b"]);
        // Lowered: both keep theirs, a newcomer waits.
        places.set_limit("codex", Some(1));
        assert_eq!(places.try_take("codex", "c"), Err((2, 1)));
        // None: no limit any more.
        places.set_limit("codex", None);
        assert_eq!(places.try_take("codex", "c"), Ok(()));
        assert_eq!(places.view()[0].limit, None);
    }
}
