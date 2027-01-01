//! Starts admitted once under a key of the client's choice (`harness_start` with
//! `idempotencyKey`), and what became of them (`harness_start_admission`), as on the Kernel
//! (`docs/agents/start-admissions.md`): a scheduled run whose answer was lost, or whose machine
//! stopped meanwhile, never starts twice, and its client learns whether it ran.
//!
//! One key covers the session and its first message. The admission is on the disk before anything
//! of the session exists, in `<data>/start-admissions.json`, beside the sessions: it outlives the
//! deletion of its own. Whether the message may have reached the engine is not said there but by
//! the turn's journal, whose `sent` row is on the disk before the message goes
//! (`Harness::first_message`), wherever the daemon or the machine stops.

use super::admission::Asked;
use super::*;
use orcharness_rpc::admission::{StartAdmissionView, StartState};

const FILE: &str = "start-admissions.json";
/// How long an admitted key is kept: 30 days, as the Kernel's.
const KEPT_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Keys kept at most, the newest ones.
const MOST: usize = 10_000;

/// One admitted start.
#[derive(Clone, Debug, PartialEq)]
struct Start {
    key: String,
    request: String,
    task: String,
    /// The session's folder in the data, by which its journal is found.
    session: String,
    at: i64,
    /// The daemon stopped before its first turn gave the message to the engine.
    interrupted: bool,
    /// The session was deleted since; `sent` then says what its journal said.
    deleted: bool,
    sent: bool,
}

impl Start {
    fn row(&self) -> Value {
        json!({"key": self.key, "request": self.request, "taskId": self.task,
            "session": self.session, "admittedAtMs": self.at, "interrupted": self.interrupted,
            "deleted": self.deleted, "sent": self.sent})
    }

    fn read(row: &Value) -> Option<Self> {
        let text = |key: &str| row[key].as_str().map(str::to_owned);
        Some(Self {
            key: text("key")?,
            request: text("request")?,
            task: text("taskId")?,
            session: text("session")?,
            at: row["admittedAtMs"].as_i64()?,
            interrupted: row["interrupted"].as_bool()?,
            deleted: row["deleted"].as_bool()?,
            sent: row["sent"].as_bool()?,
        })
    }

    fn loaded<'a>(&self, state: &'a State) -> Option<&'a Session> {
        state
            .sessions
            .get(&self.task)
            .filter(|session| session.runs.file_name() == Some(self.session.as_ref()))
    }

    /// Whether its first message may have reached the engine.
    fn sent(&self, data: &Path) -> Result<bool, String> {
        match self.deleted {
            true => Ok(self.sent),
            false => sent_evidence(&data.join(&self.session).join("1.jsonl")),
        }
    }
}

/// The admitted starts of a data directory.
#[derive(Default)]
pub(super) struct Starts {
    data: PathBuf,
    /// Every key admitted since then is still known.
    since: i64,
    list: Vec<Start>,
    /// Why they cannot be read: no key is admitted then, rather than one started twice.
    unreadable: Option<String>,
}

impl Starts {
    /// Those of `data`. The first daemon that keeps keys says since when it does.
    pub(super) fn open(data: &Path) -> Self {
        let mut starts = Self {
            data: data.to_owned(),
            since: now_millis() as i64,
            ..Self::default()
        };
        let file = data.join(FILE);
        let read = match fs::read(&file) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if let Err(error) = starts.save() {
                    let _ = writeln!(std::io::stderr(), "admitted starts not kept yet: {error}");
                }
                return starts;
            }
            read => read.map_err(|error| error.to_string()),
        };
        let kept = read.and_then(|bytes| {
            let kept: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            let list = kept["starts"].as_array().ok_or("no list")?.iter();
            let list = list.map(Start::read).collect::<Option<Vec<_>>>();
            let since = kept["knownSinceMs"].as_i64().ok_or("no date")?;
            Ok((since, list.ok_or("a start that does not read")?))
        });
        match kept {
            Ok((since, list)) => (starts.since, starts.list) = (since, list),
            Err(error) => {
                starts.unreadable = Some(format!("{}: {error}", file.display()));
            }
        }
        starts
    }

    /// On the disk when it returns, and whole at any moment.
    fn save(&self) -> std::io::Result<()> {
        let next = self.data.join("start-admissions.next");
        let rows: Vec<Value> = self.list.iter().map(Start::row).collect();
        let kept = json!({"knownSinceMs": self.since, "starts": rows});
        let mut file =
            os::private(OpenOptions::new().write(true).create(true).truncate(true)).open(&next)?;
        file.write_all(kept.to_string().as_bytes())?;
        file.sync_all()?;
        fs::rename(&next, self.data.join(FILE))?;
        os::sync_dir(&self.data)
    }

    /// Changes the list and saves it, or changes nothing.
    fn change(&mut self, change: impl FnOnce(&mut Self)) -> Result<(), String> {
        if let Some(why) = &self.unreadable {
            return Err(why.clone());
        }
        let before = (self.since, self.list.clone());
        change(self);
        if before == (self.since, self.list.clone()) {
            return Ok(());
        }
        self.save().map_err(|error| {
            (self.since, self.list) = before;
            format!("{}: {error}", self.data.join(FILE).display())
        })
    }

    /// Admits the start of `task`, whose session will be `session`: durable when it returns.
    pub(super) fn admit(&mut self, asked: &Asked, task: &str, session: &str) -> Result<(), String> {
        let start = Start {
            key: asked.key.clone(),
            request: asked.request.clone(),
            task: task.into(),
            session: session.into(),
            at: now_millis() as i64,
            interrupted: false,
            deleted: false,
            sent: false,
        };
        self.change(|starts| {
            starts.forget(start.at, MOST - 1);
            starts.list.push(start);
        })
        .map_err(|error| format!("start not admitted, nothing started: {error}"))
    }

    /// Forgets the keys past their time or beyond `most`, and says since when none was. Every key
    /// as old as the last one forgotten goes with it: the date stays exact.
    fn forget(&mut self, now: i64, most: usize) {
        let mut ages: Vec<i64> = self.list.iter().map(|start| start.at).collect();
        ages.sort_unstable();
        let old = ages.iter().copied().take_while(|at| *at < now - KEPT_MS);
        let over = ages[..ages.len().saturating_sub(most)].iter().copied();
        if let Some(last) = old.chain(over).max() {
            self.list.retain(|start| start.at > last);
            self.since = self.since.max(last + 1);
        }
    }

    /// Frees the key of a start refused before its session was there.
    pub(super) fn withdraw(&mut self, session: &str) -> Result<(), String> {
        self.change(|starts| starts.list.retain(|start| start.session != session))
    }

    pub(super) fn task(&self, runs: &Path) -> Option<String> {
        let name = runs.file_name()?.to_str()?;
        self.list
            .iter()
            .find(|s| !s.deleted && s.session == name)
            .map(|s| s.task.clone())
    }

    /// The daemon stops, or stopped, before the first turn of `session` gave its message.
    pub(super) fn cut(&mut self, session: &str) -> Result<(), String> {
        let Some(index) = self
            .list
            .iter()
            .position(|s| s.session == session && !s.deleted)
        else {
            return Ok(());
        };
        self.cut_at(index)
    }

    fn cut_at(&mut self, index: usize) -> Result<(), String> {
        if self.list[index].interrupted || self.list[index].sent(&self.data)? {
            return Ok(());
        }
        self.change(|starts| starts.list[index].interrupted = true)
    }

    /// Only a missing session or one interrupted on its first turn needs a decision.
    pub(super) fn recover(&mut self, skip: &HashSet<&std::ffi::OsStr>) {
        for index in 0..self.list.len() {
            let start = &self.list[index];
            if start.deleted || skip.contains(std::ffi::OsStr::new(&start.session)) {
                continue;
            }
            if let Err(error) = self.cut_at(index) {
                let _ = writeln!(
                    std::io::stderr(),
                    "admitted starts not brought up to date: {error}"
                );
            }
        }
    }

    /// The deletion of `session`: its key stays known, with whether its message was sent and
    /// nothing else of it. Before its files go, since only they say so; `false`: they stayed.
    pub(super) fn retire(&mut self, session: &str, gone: bool) -> Result<(), String> {
        let Some(index) = self.list.iter().position(|s| s.session == session) else {
            return self.unreadable.clone().map_or(Ok(()), Err);
        };
        let sent = self.list[index].sent(&self.data)?;
        self.change(|starts| {
            starts.list[index].sent = sent;
            starts.list[index].deleted = gone;
        })
    }
}

impl State {
    /// Whether the start `asked` was admitted already, and gets its first answer again. Refused
    /// when its key came with another request, and when it leads to no turn any more. No refusal
    /// names the task: `harness_start_admission` does.
    pub(super) fn started(&self, asked: Option<&Asked>) -> Result<bool, String> {
        let known = asked.and_then(|asked| {
            let mut list = self.starts.list.iter();
            Some((list.find(|start| start.key == asked.key)?, asked))
        });
        let Some((start, asked)) = known else {
            return Ok(false);
        };
        if start.request != asked.request {
            return Err(admission::USED.into());
        }
        match self.start_state(start)?.0 {
            StartState::Interrupted => Err(
                "this start was admitted, then stopped before its first turn: nothing was sent \
                 to the engine, and this idempotency key starts nothing more. Start again with \
                 a new key and a new task"
                    .into(),
            ),
            StartState::Deleted => Err(
                "the session started under this idempotency key was deleted since: start again \
                 with a new key and a new task"
                    .into(),
            ),
            // The journal proves the send, but only the original session can supply the receipt.
            StartState::Started if start.loaded(self).is_none() => {
                Err("Cannot replay the start of an unreadable Bash session".into())
            }
            StartState::Starting | StartState::Started | StartState::Failed => Ok(true),
        }
    }

    /// Where a start stands, and whether its message may have reached the engine.
    fn start_state(&self, start: &Start) -> Result<(StartState, bool), String> {
        let sent = start.sent(&self.starts.data)?;
        if !sent
            && !start.deleted
            && self
                .aside
                .iter()
                .any(|s| s.runs.file_name() == Some(start.session.as_ref()))
        {
            return Err("Cannot verify the first turn of an unreadable Bash session".into());
        }
        let state = match start.loaded(self) {
            _ if start.deleted => StartState::Deleted,
            _ if sent => StartState::Started,
            _ if start.interrupted => StartState::Interrupted,
            Some(session) if session.state == "running" && session.turns == 1 => {
                StartState::Starting
            }
            // Its first turn ended without a message.
            Some(_) => StartState::Failed,
            None if self
                .making
                .get(&start.task)
                .is_some_and(|m| m.name == start.session) =>
            {
                StartState::Starting
            }
            None => StartState::Interrupted,
        };
        Ok((state, sent))
    }

    /// `harness_start_admission`.
    pub(super) fn start_admission(&self, params: &Value) -> Answer {
        let asked = Asked::read("harness_start_admission", params)?;
        let asked = asked.ok_or("missing field: idempotencyKey")?;
        if let Some(why) = &self.starts.unreadable {
            return Err(format!("the admitted starts cannot be read: {why}"));
        }
        let start = (self.starts.list.iter()).find(|start| start.key == asked.key);
        let state = start.map(|start| self.start_state(start)).transpose()?;
        let view = StartAdmissionView {
            admitted: start.is_some(),
            task_id: start.map(|start| start.task.clone()),
            admitted_at_ms: start.map(|start| start.at),
            state: state.map(|(state, _)| state),
            turn_started: state.map(|(_, sent)| sent),
            known_since_ms: self.starts.since,
        };
        serde_json::to_value(view).map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(key: &str) -> Asked {
        let params = json!({"taskId": "t", "consigne": "go", "idempotencyKey": key});
        Asked::read("harness_start", &params).unwrap().unwrap()
    }

    fn keys(starts: &Starts) -> Vec<&str> {
        starts.list.iter().map(|start| &*start.session).collect()
    }

    #[test]
    fn sent_evidence_distinguishes_a_cut_tail_from_a_broken_row() {
        let data = tempfile::tempdir().unwrap();
        let journal = data.path().join("1.jsonl");
        for broken in ["", "{", "broken"] {
            fs::write(&journal, format!("{broken}\n")).unwrap();
            assert!(sent_evidence(&journal).is_err());
            fs::write(&journal, format!("{broken}\n{{\"role\":\"sent\"}}\n")).unwrap();
            assert!(sent_evidence(&journal).unwrap());
        }
        fs::write(&journal, "{\n{\"role\":\"se").unwrap();
        assert!(sent_evidence(&journal).is_err());
        fs::write(&journal, b"\xff\n{\"role\":\"sent\"}").unwrap();
        assert!(sent_evidence(&journal).unwrap());
    }

    #[test]
    fn quarantine_never_proves_a_key_was_not_sent() {
        let data = tempfile::tempdir().unwrap();
        let mut starts = Starts::open(data.path());
        let params = json!({"taskId":"t","consigne":"go","idempotencyKey":"k",
            "offline":true,"permissionMode":"plan","placement":"folder"});
        let start = Asked::read("harness_start", &params).unwrap().unwrap();
        starts.admit(&start, "t", "run").unwrap();
        let runs = data.path().join("run");
        fs::create_dir(&runs).unwrap();
        fs::write(runs.join("session.json"), "{").unwrap();
        let check = json!({"idempotencyKey":"k"});
        let state = read_sessions(data.path()).unwrap();
        assert!(state.held_task("t"));
        assert!(state.start_admission(&check).is_err());
        assert!(
            state
                .started(Some(&start))
                .unwrap_err()
                .contains("unreadable")
        );
        assert!(!Starts::open(data.path()).list[0].interrupted);

        let journal = runs.join("1.jsonl");
        fs::create_dir(&journal).unwrap();
        assert!(state.start_admission(&check).is_err());
        assert!(starts.cut("run").is_err());
        assert!(starts.retire("run", true).is_err());
        fs::remove_dir(&journal).unwrap();
        // Cut while its rows were written: the message leaves after a whole one.
        fs::write(&journal, "{\"role\":\"start\"}\n{\"role\":\"se").unwrap();
        assert!(!sent_evidence(&journal).unwrap());
        fs::write(&journal, "\n{\"role\":\"sent\"}\n").unwrap();
        let state = read_sessions(data.path()).unwrap();
        let admission = state.start_admission(&check).unwrap();
        assert_eq!(admission["turnStarted"], true);
        assert_eq!(admission["state"], "started");
        let daemon = Arc::new(Daemon {
            org: Default::default(),
            data: data.path().into(),
            state: Mutex::new(state),
            settled: Condvar::new(),
            ending: AtomicBool::new(false),
        });
        let replay = || daemon.start(&params, "harness_start");
        assert!(replay().unwrap_err().contains("unreadable"));
        let record = json!({"taskId":"t","folder":runs,"created":1,"turns":1,"offline":true});
        fs::write(runs.join("session.json"), record.to_string()).unwrap();
        *daemon.state.lock().unwrap() = read_sessions(data.path()).unwrap();
        assert_eq!(replay().unwrap()["offline"], true);
    }

    #[test]
    fn a_key_is_kept_30_days_and_the_newest_10_000_with_the_date_none_was_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let mut starts = Starts::open(dir.path());
        let first = starts.since;
        assert!(first > 0 && dir.path().join(FILE).is_file());
        for n in 0..4 {
            starts
                .admit(&asked(&n.to_string()), "t", &format!("s{n}"))
                .unwrap();
        }
        assert_eq!(starts.since, first);
        let now = now_millis() as i64;
        // Two of one instant, past the 30 days by one, then two within them.
        for (start, age) in starts
            .list
            .iter_mut()
            .zip([KEPT_MS + 1, KEPT_MS + 1, KEPT_MS, 5])
        {
            start.at = now - age;
        }
        let mut pruned = Starts {
            list: starts.list.clone(),
            ..Starts::default()
        };
        pruned.forget(now, MOST);
        assert_eq!(keys(&pruned), ["s2", "s3"]);
        assert_eq!(pruned.since, now - KEPT_MS);
        // Beyond the count, the oldest goes, and all of its age with it.
        starts.forget(now - 10, 3);
        assert_eq!(keys(&starts), ["s2", "s3"]);
        starts.since = 0;
        starts.forget(now - 10, 1);
        assert_eq!(
            (keys(&starts), starts.since),
            (vec!["s3"], now - KEPT_MS + 1)
        );
        // Read back as it was left, by the next daemon.
        starts.save().unwrap();
        let again = Starts::open(dir.path());
        assert_eq!((&again.list, again.since), (&starts.list, starts.since));
        assert_eq!(MOST, 10_000);
    }

    /// A damaged file starts nothing: a key it held would run again.
    #[test]
    fn starts_that_cannot_be_read_admit_nothing_and_say_which_file() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(FILE),
            r#"{"knownSinceMs": 1, "starts": [{"key": "k"}]}"#,
        )
        .unwrap();
        let mut state = State {
            starts: Starts::open(dir.path()),
            ..State::default()
        };
        let error = state.starts.admit(&asked("k"), "t", "s").unwrap_err();
        assert!(
            error.starts_with("start not admitted, nothing started: "),
            "{error}"
        );
        assert!(error.contains(FILE), "{error}");
        let read = state.start_admission(&json!({"idempotencyKey": "k"}));
        assert!(read.unwrap_err().contains(FILE));
    }

    #[test]
    fn an_admission_that_cannot_be_written_is_refused_and_leaves_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut starts = Starts::open(dir.path());
        // Where the file is written first.
        fs::create_dir(dir.path().join("start-admissions.next")).unwrap();
        let error = starts.admit(&asked("k"), "t", "s").unwrap_err();
        assert!(error.starts_with("start not admitted"), "{error}");
        assert!(starts.list.is_empty());
        assert!(Starts::open(dir.path()).list.is_empty());
    }
}
