//! The engine's own sub-agents (`--subagents`), kept on our tool: a child calls `bash` as the
//! run does, in a shell session of its own, so that children work at the same time under the
//! run's sandbox, proxy and approvals. Their rows are the run's rows stamped with `agent`.

use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::Scope;

/// Children at work at the same time, at most.
pub(crate) const MOST: usize = 10;
/// In place of the report of a sub-agent its turn left behind: a client shows it as stopped.
pub(crate) const CUT_SHORT: &str = "Stopped: the turn ended before this sub-agent.";

struct Child {
    /// `{"batch": 1, "n": 2}`: the children started one after the other share a batch.
    stamp: Value,
    title: String,
    model: Value,
    running: bool,
    /// Its last words: its report, once it ends.
    answer: String,
    /// The engine's counters of its thread at its last request.
    counters: Value,
    /// Set once it is stopped: its command ends, those that wait never start.
    cut: Arc<AtomicBool>,
}

/// For a child's lane: whose, its `cut`, and a call of the engine; `Null`: it was cut.
type Call = (Value, Arc<AtomicBool>, Value);

/// What the children of a run did, told by the engine's frames.
pub(crate) struct Children {
    engine: &'static str,
    journal: Arc<Mutex<Journal>>,
    calls: Sender<Call>,
    list: HashMap<String, Child>,
    /// The last batch, numbered with those of `delegate`.
    batch: u32,
    batches: Arc<AtomicU32>,
    n: u32,
    open: bool,
    /// The batches not told as over yet.
    untold: Vec<u32>,
    /// Between the user's Stop and the next message: a child that starts is cut.
    stopped: bool,
    /// The requests of the children, by message, with what each used.
    requests: HashMap<String, [u64; 4]>,
    /// Input, output, cache read, cache written.
    tokens: [u64; 4],
    /// Told of each, so that a client asking for the end of one is answered.
    control: Option<Arc<control::Control>>,
}

/// Runs the children's commands, one session each.
struct Lanes<'a> {
    base: Harness<'a>,
    calls: Receiver<Call>,
    /// The commands of every lane, and their errors.
    ran: Arc<Mutex<[u32; 2]>>,
}

const FIELDS: [&str; 4] = [
    "input_tokens",
    "output_tokens",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
];

impl Children {
    pub(crate) fn has(&self, key: &str) -> bool {
        self.list.contains_key(key)
    }

    fn write(&self, mut row: Value, stamp: &Value) {
        row["agent"] = stamp.clone();
        let mut journal = self.journal.lock().unwrap();
        row["turn"] = json!(journal.turn);
        // The run itself says when its journal cannot be written.
        let _ = journal.write(&mut row);
    }

    /// The run did something else: its next child opens another batch.
    pub(crate) fn seal(&mut self) {
        self.open = false;
        self.settle();
    }

    /// Tells the batches that are over: no child of theirs works, none will join them.
    fn settle(&mut self) {
        for batch in std::mem::take(&mut self.untold) {
            let works = |c: &Child| c.running && c.stamp["batch"] == batch;
            if (batch == self.batch && self.open) || self.list.values().any(works) {
                self.untold.push(batch);
                continue;
            }
            self.write(
                json!({"role": "agent", "step": "closed"}),
                &json!({"batch": batch}),
            );
        }
    }

    /// `key` was stopped: its command and its background jobs end.
    pub(crate) fn cut(&self, key: &str) {
        if let Some(child) = self.list.get(key) {
            child.cut.store(true, Ordering::Release);
            let cut = Arc::clone(&child.cut);
            let _ = self.calls.send((child.stamp.clone(), cut, Value::Null));
        }
    }

    /// The user stopped the turn: its children too, until [`Children::resume`].
    pub(crate) fn stop(&mut self) {
        self.stopped = true;
        for key in self.list.keys() {
            self.cut(key);
        }
    }

    /// The run goes on with another message (`--then`).
    pub(crate) fn resume(&mut self) {
        self.stopped = false;
    }

    /// `key` starts, or starts again after its report.
    pub(crate) fn start(&mut self, key: &str, title: &str, model: &Value, effort: &Value) {
        let opens = !self.has(key) && !self.open;
        if opens {
            let batch = self.batches.fetch_add(1, Ordering::Relaxed) + 1;
            (self.batch, self.n, self.open) = (batch, 0, true);
            self.untold.push(batch);
        }
        if !self.has(key) {
            self.n += 1;
            let child = Child {
                stamp: json!({"batch": self.batch, "n": self.n}),
                title: title.to_owned(),
                model: model.clone(),
                running: false,
                answer: String::new(),
                counters: Value::Null,
                cut: Arc::default(),
            };
            self.list.insert(key.to_owned(), child);
        }
        let stopped = self.stopped;
        let child = self.list.get_mut(key).expect("just inserted");
        (child.running, child.answer) = (true, String::new());
        if stopped || child.cut.load(Ordering::Acquire) {
            child.cut = Arc::new(AtomicBool::new(stopped));
        }
        let child = &self.list[key];
        let row = json!({"role": "agent", "step": "started", "opens": opens, "engine": self.engine,
            "title": child.title, "model": child.model, "effort": effort});
        if let Some(control) = &self.control {
            control.agent(&child.stamp, None);
        }
        self.write(row, &child.stamp);
    }

    pub(crate) fn running(&self, key: &str) -> bool {
        self.list.get(key).is_some_and(|child| child.running)
    }

    /// Words of a child: a step of its work, or (`last`) its report, told when it ends.
    pub(crate) fn said(&mut self, key: &str, text: &str, last: bool) {
        let Some(child) = self.list.get_mut(key) else {
            return;
        };
        child.answer = text.to_owned();
        let stamp = child.stamp.clone();
        if !last {
            self.write(json!({"role": "said", "text": text}), &stamp);
        }
    }

    pub(crate) fn searched(&self, key: &str, id: &Value, query: &str) {
        if let Some(child) = self.list.get(key) {
            let row = json!({"role": "search", "id": id, "query": query});
            self.write(row, &child.stamp);
        }
    }

    /// Hands a `bash` call of `key` to its lane; the lane answers the engine.
    pub(crate) fn call(&self, key: &str, frame: Value) {
        if let Some(child) = self.list.get(key) {
            let cut = Arc::clone(&child.cut);
            let _ = self.calls.send((child.stamp.clone(), cut, frame));
        }
    }

    /// The last counters the engine told of `key`, replaced by `now`.
    pub(crate) fn counters(&mut self, key: &str, now: Value) -> Value {
        let child = self.list.get_mut(key);
        child.map_or(Value::Null, |c| std::mem::replace(&mut c.counters, now))
    }

    /// One request of a child: billed with the run, outside its context gauge. `message`: its id
    /// where the engine tells a request several times, its counters growing.
    pub(crate) fn request(
        &mut self,
        key: &str,
        message: Option<&str>,
        model: &Value,
        usage: &Value,
    ) {
        let Some(child) = self.list.get(key) else {
            return;
        };
        let stamp = child.stamp.clone();
        let model = match model.is_null() {
            true => child.model.clone(),
            false => model.clone(),
        };
        let told = message.map_or_else(|| (self.requests.len() + 1).to_string(), str::to_owned);
        let id = format!("agent-{}-{}-{told}", stamp["batch"], stamp["n"]);
        let before = self.requests.get(&id).copied();
        let mut count = before.unwrap_or_default();
        for (n, field) in count.iter_mut().zip(FIELDS) {
            *n = usage[field].as_u64().unwrap_or(0).max(*n);
        }
        if before == Some(count) {
            return;
        }
        let known = before.unwrap_or_default();
        for (total, (now, before)) in self.tokens.iter_mut().zip(count.iter().zip(known)) {
            *total += now - before;
        }
        self.requests.insert(id.clone(), count);
        let row = json!({"role": "assistant", "message_id": id, "model": model,
            "input_tokens": count[0], "output_tokens": count[1],
            "cache_read_tokens": count[2], "cache_write_tokens": count[3]});
        self.write(row, &stamp);
    }

    pub(crate) fn finish(&mut self, key: &str, ok: bool, why: Option<&str>) {
        let Some(child) = self.list.get_mut(key).filter(|child| child.running) else {
            return;
        };
        child.running = false;
        let (text, stamp) = (why.unwrap_or(&child.answer), child.stamp.clone());
        let row = json!({"role": "agent", "step": "finished", "ok": ok, "text": text});
        if let Some(control) = &self.control {
            control.agent_ended(&stamp);
        }
        self.write(row, &stamp);
        self.settle();
    }

    /// The engine's own total holds what the children used so far.
    pub(crate) fn counted(&mut self) {
        self.tokens = [0; 4];
    }

    /// The run is over: the children still at work end with it. Their requests, and the tokens
    /// that no total of the engine holds.
    pub(crate) fn end(mut self) -> (u32, [u64; 4]) {
        for child in self.list.values() {
            child.cut.store(true, Ordering::Release);
        }
        let mut left: Vec<String> = self
            .list
            .keys()
            .filter(|k| self.running(k))
            .cloned()
            .collect();
        left.sort_by_key(|key| self.list[key].stamp.to_string());
        for key in left {
            self.finish(&key, false, Some(CUT_SHORT));
        }
        self.seal();
        (self.requests.len() as u32, self.tokens)
    }
}

#[cfg(test)]
impl Children {
    /// Children that write their rows in `file`, and where their calls go.
    pub(crate) fn recorded(file: File) -> (Self, Receiver<Call>) {
        let (calls, received) = channel();
        let journal = Journal {
            out: BufWriter::new(file),
            redactor: Redactor::new(&[]),
            turn: 1,
            proxy_denied: 0,
        };
        let children = Children {
            engine: "claude",
            journal: Arc::new(Mutex::new(journal)),
            calls,
            list: HashMap::new(),
            batch: 0,
            batches: Arc::default(),
            n: 0,
            open: false,
            untold: Vec::new(),
            stopped: false,
            requests: HashMap::new(),
            tokens: [0; 4],
            control: None,
        };
        (children, received)
    }
}

/// Runs `turn` with sub-agents. `set` hands their list to what reads the engine's frames, `take`
/// gives it back; `answer` runs one call in a child's harness and answers the engine.
pub(crate) fn during<'a, T>(
    h: &mut Harness<'a>,
    engine: &'static str,
    set: impl FnOnce(Children),
    take: impl Fn() -> Option<Children>,
    answer: impl Fn(&mut Harness<'a>, Value) + Sync,
    turn: impl FnOnce(&mut Harness<'a>) -> T,
) -> Result<T, String> {
    let (children, lanes) = h.children(engine)?;
    let ran = Arc::clone(&lanes.ran);
    set(children);
    let used = std::cell::Cell::new((0, [0; 4]));
    let result = std::thread::scope(|scope| {
        scope.spawn(|| lanes.serve(scope, &answer));
        // However the turn ends, its children end too, or the lanes would wait for them.
        let _end = End(|| {
            if let Some(children) = take() {
                used.set(children.end());
            }
        });
        turn(h)
    });
    let (requests, [input, output, read, written]) = used.get();
    let [calls, errors] = *ran.lock().unwrap();
    let totals = &mut h.totals;
    totals.agent_requests += requests;
    totals.tool_calls += calls;
    totals.tool_errors += errors;
    totals.input_tokens += input;
    totals.output_tokens += output;
    totals.cache_read_tokens += read;
    totals.cache_write_tokens += written;
    Ok(result)
}

struct End<F: Fn()>(F);

impl<F: Fn()> Drop for End<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

impl<'a> Harness<'a> {
    /// The children of this run and what runs their commands.
    fn children(&self, engine: &'static str) -> Result<(Children, Lanes<'a>), String> {
        let (send, calls) = channel();
        let children = Children {
            engine,
            journal: Arc::clone(&self.journal),
            calls: send,
            list: HashMap::new(),
            batch: 0,
            batches: Arc::clone(&self.batches),
            n: 0,
            open: false,
            untold: Vec::new(),
            stopped: false,
            requests: HashMap::new(),
            tokens: [0; 4],
            control: self.control.clone(),
        };
        let base = self.lane(Value::Null)?;
        let ran = Arc::default();
        Ok((children, Lanes { base, calls, ran }))
    }

    /// A harness for a child: the run's rules, journal and proxy, with a session of its own.
    pub(super) fn lane(&self, stamp: Value) -> Result<Harness<'a>, String> {
        let outputs = self.outputs.as_ref().map(File::try_clone);
        // The cards of the run so far are not the child's to hear about.
        let told = self.run_dir.join("outputs").join(proxy::TOLD);
        Ok(Harness {
            cfg: self.cfg,
            redactor: self.redactor.clone(),
            totals: Totals::default(),
            run_dir: self.run_dir.clone(),
            engine_dir: self.engine_dir.clone(),
            outputs: outputs.transpose().map_err(|e| e.to_string())?,
            saved_bytes: Arc::clone(&self.saved_bytes),
            started: self.started,
            meter: None,
            metered_turn: None,
            environment: String::new(),
            profile: Value::Null,
            new_session: false,
            first_request: None,
            start_facts: Value::Null,
            sandbox: self.sandbox.sibling(),
            approvals: None,
            told: std::fs::metadata(told).map_or(0, |info| info.len()),
            journal: Arc::clone(&self.journal),
            stamp: Some(stamp),
            report: None,
            batches: Arc::clone(&self.batches),
            token: self.token.clone(),
            control: None,
            hooks: None,
            left: None,
        })
    }
}

impl<'a> Lanes<'a> {
    /// Until the `Children` that sends the calls is gone. `run` runs one call in the child's
    /// harness and answers the engine.
    fn serve<'s, 'e, F>(self, scope: &'s Scope<'s, 'e>, run: &'s F)
    where
        'a: 's,
        F: Fn(&mut Harness<'a>, Value) + Sync,
    {
        let mut lanes: HashMap<String, Sender<(Arc<AtomicBool>, Value)>> = HashMap::new();
        for (stamp, cut, frame) in self.calls {
            let key = stamp.to_string();
            // Cut before it ran anything: nothing to end.
            if frame.is_null() && !lanes.contains_key(&key) {
                continue;
            }
            let lane = lanes.entry(key).or_insert_with(|| {
                let (send, frames) = channel::<(Arc<AtomicBool>, Value)>();
                let (harness, ran) = (self.base.lane(stamp), Arc::clone(&self.ran));
                scope.spawn(move || {
                    let Ok(mut harness) = harness else { return };
                    for (cut, frame) in frames {
                        if frame.is_null() {
                            harness.sandbox.closing = None;
                            harness.sandbox.end_background(false);
                        } else if !cut.load(Ordering::Acquire) {
                            harness.sandbox.closing = Some(cut);
                            run(&mut harness, frame);
                        }
                    }
                    let mut ran = ran.lock().unwrap();
                    ran[0] += harness.totals.tool_calls;
                    ran[1] += harness.totals.tool_errors;
                });
                send
            });
            let _ = lane.send((cut, frame));
        }
    }
}
