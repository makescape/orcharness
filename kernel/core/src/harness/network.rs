//! The way off the machine of a task's kernel in Auto, on macOS: the host's HTTPS proxy
//! ([`StartProxy`], `orcharness-kernel-host`). The proxy moves bytes; what it may connect
//! to is decided here, by the path of every other request: the policy, the mode, the
//! taint, a card, and the journal before anything leaves.
//!
//! - Package registries ([`REGISTRIES`]) pass without a card, a tainted task's included:
//!   an install after a `.env` was named is still an install. They are an exit all the
//!   same: what is asked of them can carry data, and what CONNECT carries is not seen.
//! - Any other public host takes a card, naming it, that the user allows once (for the
//!   cell or the command that asked) or for the turn. A refusal holds for the turn, as one
//!   of Docker does (`Harness::decide`). The card goes when the cell or command ends, or
//!   the turn is stopped.
//! - An explicit `Deny` of `host:net.connect` refuses them all, registries included.
//! - A tunnel lasts as long as the answer that opened it ([`Lease`]): « once », the cell or
//!   command that asked; « for this turn », the turn. Any of them closes when the task
//!   meets a new secret. A registry's lasts as long as its kernel.
//!
//! Each kernel process has a credential of its own (the task's kernel, each background
//! command), which ends with it: two tasks share neither credentials nor answers.
use super::taint::Taint;
use super::{Harness, HarnessState, TurnControl};
use crate::permissions::{Decision, PermissionMode, PermissionRequest, RequestKind, Rule};
use orcharness_kernel_python::{KernelNetwork, Pass, Proxy};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

/// The request of a connection, as the policy and its card name it. Never a call a cell
/// can make itself.
pub(crate) const CONNECTION: &str = "net.connect";
/// The one port the proxy carries.
const HTTPS: u16 = 443;
/// Public package registries, by exact name: what npm, pnpm, bun, pip, cargo and go ask.
const REGISTRIES: [&str; 7] = [
    "registry.npmjs.org",
    "pypi.org",
    "files.pythonhosted.org",
    "index.crates.io",
    "static.crates.io",
    "proxy.golang.org",
    "sum.golang.org",
];
/// Kept for the model per cell or command: a program that retries repeats itself.
const NOTICES: usize = 8;
/// How often a wait looks again at what may end it.
const LOOK: Duration = Duration::from_millis(100);

/// Starts the host's proxy on 127.0.0.1, on the given port when it is not 0.
pub type StartProxy = fn(Arc<dyn ProxyGate>, u16) -> std::io::Result<Box<dyn RunningProxy>>;

/// A proxy that listens until it is dropped.
pub trait RunningProxy: Send {
    /// Its port on 127.0.0.1.
    fn port(&self) -> u16;
    /// False once it stopped listening by itself.
    fn alive(&self) -> bool;
    /// An answer may have ended: each open tunnel asks again whether it still holds
    /// ([`ProxyGate::holds`]), at once rather than at its next look.
    fn revoke(&self) {}
}

/// How long a tunnel the harness let open may last: the reach of the answer that opened
/// it. It closes once [`ProxyGate::holds`] says no more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lease {
    /// A package registry: as long as its kernel runs.
    Kernel,
    /// « Once »: while the cell or command that asked runs (`generation`), and the task
    /// meets no new secret (`epoch`).
    Cell {
        /// The run of the cell or command, as [`Pass::cell`] counts them.
        generation: u64,
        /// The task's secrets met so far, as [`TaskProxy::tainted`] counts them.
        epoch: u64,
    },
    /// « For this turn »: until the turn ends, and while the task meets no new secret.
    Turn {
        /// The turn the answer was given in.
        turn: u32,
        /// The task's secrets met so far.
        epoch: u64,
    },
}

/// A connection the harness allowed: how long its tunnel may last, and the kernel, the
/// cell or command and the turn it was asked in, which alone hear of its failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allowed {
    /// How long its tunnel may last.
    pub lease: Lease,
    /// The kernel that asked: its failure is journaled under it, even once it ended.
    pub kernel: String,
    /// The run of the cell or command that asked, as [`Pass::cell`] counts them.
    pub generation: u64,
    /// The turn it was asked in.
    pub turn: u32,
}

/// What the proxy asks of the harness.
pub trait ProxyGate: Send + Sync {
    /// Whether a kernel that still runs holds `credential`.
    fn knows(&self, credential: &str) -> bool;
    /// Decides on a connection to `host`, journaled before it returns; waits as long as a
    /// person does to answer a card. The error is the reason, for the program that asked;
    /// an allowed tunnel lasts as long as its [`Lease`].
    fn allow(&self, credential: &str, host: &str, port: u16) -> Result<Allowed, String>;
    /// Whether a tunnel `allow` opened may stay open: its kernel runs and its answer holds.
    fn holds(&self, credential: &str, lease: &Lease) -> bool {
        let _ = lease;
        self.knows(credential)
    }
    /// An allowed connection could not be made: told to the cell or command that asked,
    /// journaled in its turn.
    fn failed(&self, credential: &str, allowed: &Allowed, host: &str, reason: &str);
}

/// One kernel process that holds a credential.
struct Run {
    kernel: String,
    /// A cell or a command runs in it now.
    live: bool,
    /// The engine's own classifier let that cell through, or the one that started that
    /// command ([`TaskProxy::judged`]).
    judged: bool,
    /// Hosts a person or a grant allowed for this cell or command, how many sources tainted
    /// the task then (a new one asks again), and the turn an answer for the turn holds in
    /// (a command that goes on past it asks again).
    allowed: HashMap<String, (usize, Option<u32>)>,
    /// Hosts refused to it while no turn ran: such a refusal is its own (one of a turn holds
    /// for the turn, `Grants::refused`).
    refused: HashMap<String, String>,
    /// One more at each start or end of a cell or command: a card raised for one never
    /// serves the next, however soon it starts.
    generation: u64,
    /// Its connections waiting for a card, since when, and the time spent before.
    waiting: usize,
    since: Option<Instant>,
    waited: Duration,
    notices: Vec<String>,
}

impl Run {
    fn note(&mut self, notice: String) {
        if self.notices.len() < NOTICES && !self.notices.contains(&notice) {
            self.notices.push(notice);
        }
    }

    fn wait(&mut self) {
        self.waiting += 1;
        self.since.get_or_insert_with(Instant::now);
    }

    fn resume(&mut self) {
        self.waiting -= 1;
        if self.waiting == 0 {
            self.waited += self.since.take().map_or(Duration::ZERO, |t| t.elapsed());
        }
    }
}

#[derive(Default)]
struct Runs {
    /// By credential.
    open: HashMap<String, Run>,
    /// Hosts whose card is up: one card whatever the number of connections.
    asking: HashSet<String>,
}

/// The proxy of one task, started with its first kernel and stopped with the task.
pub(super) struct TaskProxy {
    harness: Weak<HarnessState>,
    start: StartProxy,
    task: String,
    turn: AtomicU32,
    control: TurnControl,
    proxy: Mutex<Option<Box<dyn RunningProxy>>>,
    /// Where it listened first: the kernels know it there, a failed restart included.
    port: std::sync::atomic::AtomicU16,
    runs: Mutex<Runs>,
    /// A card was answered, or a cell ended.
    changed: Condvar,
    /// The secrets the task met since it opened, counted: a tunnel opened before the last
    /// one closes ([`Lease`]).
    epoch: AtomicU64,
    /// The turn of `turn` is not over yet.
    turn_open: AtomicBool,
    /// The cell about to run was judged by the engine's own classifier, in a session
    /// someone answers (`TurnHandler::judged`): its connections need no card.
    judged: AtomicBool,
}

impl std::fmt::Debug for TaskProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskProxy")
            .field("task", &self.task)
            .finish_non_exhaustive()
    }
}

/// What the kernels hold of it. `command`: for the background commands of one cell, whether
/// that cell was judged, whichever cell runs once they do.
#[derive(Debug)]
struct Door {
    proxy: Arc<TaskProxy>,
    command: Option<bool>,
}

/// What the proxy's thread holds of it: never what keeps it alive.
struct Gate(Weak<TaskProxy>);

struct TaskPass {
    proxy: Arc<TaskProxy>,
    command: Option<bool>,
    credential: String,
    port: u16,
}

impl Harness {
    /// The network of the kernels of `task_id`: its own local servers and, when the host
    /// has a proxy and web access is on, the way out. `None` where no kernel gets any.
    pub(super) fn kernel_network(
        &self,
        task_id: &str,
        turn: u32,
        control: &TurnControl,
    ) -> (Option<KernelNetwork>, Option<Arc<TaskProxy>>) {
        // A benchmark run keeps the kernel's network as it was: none (`HarnessConfig::baseline`).
        if self.config.baseline || orcharness_kernel_sandbox::backend() != Some("seatbelt") {
            return (None, None);
        }
        let proxy = self
            .config
            .proxy
            .filter(|_| self.config.flags.on(crate::flags::Flag::WebAccess) && self.org_network())
            .map(|start| {
                Arc::new(TaskProxy {
                    harness: Arc::downgrade(&self.0),
                    start,
                    task: task_id.into(),
                    turn: AtomicU32::new(turn),
                    control: control.clone(),
                    proxy: Mutex::default(),
                    port: std::sync::atomic::AtomicU16::new(0),
                    runs: Mutex::default(),
                    changed: Condvar::new(),
                    epoch: AtomicU64::new(0),
                    // No turn runs until one starts ([`TaskProxy::turn`]).
                    turn_open: AtomicBool::new(false),
                    judged: AtomicBool::new(false),
                })
            });
        if let Some(proxy) = &proxy {
            self.proxies()
                .insert(task_id.to_owned(), Arc::downgrade(proxy));
        }
        let door = proxy
            .clone()
            .map(|proxy| Door {
                proxy,
                command: None,
            })
            .map(|door| Arc::new(door) as Arc<dyn Proxy>);
        (Some(KernelNetwork::new(door)), proxy)
    }
}

impl Harness {
    /// The proxy of each open task that has one, for [`Self::tunnels_tainted`]; its entry
    /// goes when the task closes or is deleted.
    pub(super) fn proxies(&self) -> MutexGuard<'_, HashMap<String, Weak<TaskProxy>>> {
        self.0.proxies.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `task_id` met a new secret: its tunnels other than to a registry close.
    pub(super) fn tunnels_tainted(&self, task_id: &str) {
        let proxy = self.proxies().get(task_id).and_then(Weak::upgrade);
        if let Some(proxy) = proxy {
            proxy.tainted();
        }
    }
}

impl TaskProxy {
    /// The answers of the last turn no longer hold.
    pub fn turn(&self, turn: u32) {
        self.turn.store(turn, Ordering::SeqCst);
        self.turn_open.store(true, Ordering::SeqCst);
    }

    /// The next cell was judged by the engine's own classifier, or not. Returns the door of
    /// the background commands it starts, which may outlive it.
    pub fn judged(self: &Arc<Self>, judged: bool) -> Arc<dyn Proxy> {
        self.judged.store(judged, Ordering::SeqCst);
        Arc::new(Door {
            proxy: Arc::clone(self),
            command: Some(judged),
        })
    }

    /// The turn ended: what was allowed for it closes.
    pub fn end_turn(&self) {
        self.turn_open.store(false, Ordering::SeqCst);
        self.revoke();
    }

    /// The task met a new secret: every tunnel but a registry's closes.
    fn tainted(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.revoke();
    }

    /// Each open tunnel asks again whether its answer holds.
    fn revoke(&self) {
        let proxy = self.proxy.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(running) = proxy.as_ref() {
            running.revoke();
        }
    }

    /// Whether a tunnel of `credential` that `lease` opened may stay open.
    fn holds(&self, credential: &str, lease: &Lease) -> bool {
        let runs = self.runs();
        let Some(run) = runs.open.get(credential) else {
            return false;
        };
        let epoch = self.epoch.load(Ordering::SeqCst);
        match *lease {
            Lease::Kernel => true,
            Lease::Cell {
                generation,
                epoch: then,
            } => run.live && run.generation == generation && then == epoch,
            Lease::Turn { turn, epoch: then } => {
                self.turn.load(Ordering::SeqCst) == turn
                    && self.turn_open.load(Ordering::SeqCst)
                    && then == epoch
            }
        }
    }

    fn runs(&self) -> MutexGuard<'_, Runs> {
        self.runs.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The port of the running proxy; one that stopped is started again where it was, for
    /// the kernels that know it there.
    fn listening(self: &Arc<Self>) -> Result<u16, String> {
        let mut proxy = self.proxy.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(running) = proxy.as_ref().filter(|running| running.alive()) {
            return Ok(running.port());
        }
        drop(proxy.take());
        let port = self.port.load(Ordering::SeqCst);
        let gate = Arc::new(Gate(Arc::downgrade(self)));
        let started = (self.start)(gate, port)
            .map_err(|error| format!("the harness's proxy could not start ({error})"))?;
        let port = started.port();
        self.port.store(port, Ordering::SeqCst);
        *proxy = Some(started);
        Ok(port)
    }

    /// Why no card can be raised or waited for now: whoever would use its answer is gone,
    /// the cell or command of `generation` included once another one started.
    fn over(&self, runs: &Runs, credential: &str, generation: u64) -> Option<&'static str> {
        if self.control.interrupted() || self.control.turn_stopped().is_some() {
            return Some("the turn was stopped");
        }
        (!runs
            .open
            .get(credential)
            .is_some_and(|run| run.live && run.generation == generation))
        .then_some("the cell or command that asked for it ended")
    }

    fn allow(&self, credential: &str, host: &str, port: u16) -> Result<Allowed, String> {
        // A secret met from now on closes what is decided here, a card's wait included:
        // counted before the taint is read, and again with it after each wait.
        let mut epoch = self.epoch.load(Ordering::SeqCst);
        // The cell or command this connection comes from, as it is now: a later one never
        // gets what is decided for it, however long this takes.
        let (kernel, generation) = self
            .runs()
            .open
            .get(credential)
            .map(|run| (run.kernel.clone(), run.generation))
            .ok_or("this kernel ended")?;
        let harness = self
            .harness
            .upgrade()
            .map(Harness)
            .ok_or("the harness closed")?;
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let named = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':');
        if host.is_empty() || host.len() > 253 || !host.chars().all(named) {
            return Err("this is not the name of a host".into());
        }
        let turn = self.turn.load(Ordering::SeqCst);
        let allowed = |lease| Allowed {
            lease,
            kernel: kernel.clone(),
            generation,
            turn,
        };
        let told = |decision: &str, by: &str, who: Option<&str>, reason: Option<&str>| {
            let mut payload = json!({
                "kernel": kernel, "host": host, "port": port, "decision": decision, "by": by,
            });
            // Who answered this very connection: a person, the engine's judgement, nobody.
            if let Some(who) = who {
                payload["answeredBy"] = json!(who);
            }
            if let Some(reason) = reason {
                payload["reason"] = json!(reason);
            }
            harness
                .record(&self.task, Some(turn), "kernel.connection", payload)
                .map(drop)
                .map_err(|_| "it could not be journaled".to_owned())
        };
        let record = |decision: &str, by: &str, reason| told(decision, by, None, reason);
        let refused = |by: &str, who: Option<&str>, reason: String| {
            // Told to the cell or command it came from while it runs, never to the one
            // after it.
            let mut runs = self.runs();
            let run = runs.open.get_mut(credential);
            if let Some(run) = run.filter(|run| run.live && run.generation == generation) {
                run.note(format!("Connection to {host}:{port} refused: {reason}."));
            }
            drop(runs);
            told("deny", by, who, Some(&reason))?;
            Err(reason)
        };
        let refuse = |by: &str, reason: String| refused(by, None, reason);
        if port != HTTPS {
            return refuse("proxy", "only HTTPS, port 443, leaves the sandbox".into());
        }
        let request = PermissionRequest {
            kind: RequestKind::HostCall,
            name: CONNECTION.into(),
            input: json!({ "host": host, "port": port }),
        };
        let policy = harness.config.policy.evaluate(&request);
        if policy.rule == Rule::Deny {
            let reason = policy
                .reason
                .unwrap_or_else(|| format!("refused by policy ({})", request.key()));
            return refuse("policy", reason);
        }
        // Before a card, a grant or the engine's own judgement: none of them widens a rule.
        let registry = REGISTRIES.contains(&host.as_str());
        if let Err(refusal) = harness.org_host(&host, registry) {
            return refuse("organization", refusal.to_string());
        }
        if registry {
            return record("allow", "registry", None).map(|()| allowed(Lease::Kernel));
        }
        let lease = |turn_wide: bool, epoch: u64| match turn_wide {
            true => Lease::Turn { turn, epoch },
            false => Lease::Cell { generation, epoch },
        };
        // Between two turns nothing holds for a turn: no answer for one applies, and a card
        // offers the command alone.
        let turn_open =
            || self.turn_open.load(Ordering::SeqCst) && self.turn.load(Ordering::SeqCst) == turn;
        // From the journal, where every source is before it counts for an exit.
        let read_taint = || {
            harness
                .journal
                .task_kinds(&[&self.task], &["task.tainted"])
                .map(|events| Taint::journaled(&events))
                .map_err(|_| "the journal could not be read".to_owned())
        };
        let mut tainted = read_taint()?;
        let mut sources = tainted.sources().len();
        let grouping = format!("{}:{}", request.key(), request.input["host"]);
        let mut runs = self.runs();
        let mut waited = false;
        // Until this connection is answered, or asks itself.
        let known = loop {
            if let Some(reason) = self.over(&runs, credential, generation) {
                break Some(Err(("harness", reason.to_owned())));
            }
            // Refused for this turn since this command was allowed: the refusal holds while
            // the turn runs.
            if let Some(reason) = harness
                .grants()
                .refused(&self.task, turn, &grouping)
                .filter(|_| turn_open())
            {
                break Some(Err(("permission", reason.to_owned())));
            }
            let run = runs.open.get_mut(credential).expect("a live run is open");
            if let Some(reason) = run.refused.get(&host) {
                break Some(Err(("permission", reason.clone())));
            }
            if let Some((_, held)) = run.allowed.get(&host).filter(|(known, held)| {
                *known == sources && held.is_none_or(|held| held == turn && turn_open())
            }) {
                break Some(Ok(lease(held.is_some(), epoch)));
            }
            if !runs.asking.contains(&host) {
                runs.asking.insert(host.clone());
                break None;
            }
            if !std::mem::replace(&mut waited, true) {
                let run = runs.open.get_mut(credential).expect("a live run is open");
                run.wait();
            }
            runs = self
                .changed
                .wait_timeout(runs, LOOK)
                .unwrap_or_else(|p| p.into_inner())
                .0;
            // What tainted the task while this waited behind another card (a cell read
            // `.env`): counted before the cache or a card is consulted again.
            drop(runs);
            let counted = self.epoch.load(Ordering::SeqCst);
            let again = read_taint();
            runs = self.runs();
            match again {
                Ok(now) => {
                    sources = now.sources().len();
                    tainted = now;
                    epoch = counted;
                }
                Err(reason) => {
                    if let Some(run) = runs.open.get_mut(credential) {
                        run.resume();
                    }
                    return Err(reason);
                }
            }
        };
        if waited {
            if let Some(run) = runs.open.get_mut(credential) {
                run.resume();
            }
        }
        if let Some(known) = known {
            drop(runs);
            return match known {
                Ok(lease) => record("allow", "permission", None).map(|()| allowed(lease)),
                Err((by, reason)) => refuse(by, reason),
            };
        }
        let mut judged = false;
        if let Some(run) = runs.open.get_mut(credential) {
            run.wait();
            judged = run.judged;
        }
        drop(runs);
        let gone = || self.over(&self.runs(), credential, generation).is_some();
        let decision = harness.authorize_connection(
            &self.task,
            turn,
            PermissionMode::Auto,
            tainted.sources(),
            request,
            judged,
            &turn_open,
            &gone,
        );
        let mut runs = self.runs();
        runs.asking.remove(&host);
        let over = self.over(&runs, credential, generation);
        if let Some(run) = runs.open.get_mut(credential) {
            run.resume();
        }
        let who = match (&over, &decision) {
            // Whatever was answered, it came for nobody.
            (Some(_), _) => Some("harness"),
            (None, Ok((_, _, by))) => *by,
            (None, Err(_)) => None,
        };
        let answer = match (decision, over) {
            (Err(_), _) => Err("it could not be journaled".to_owned()),
            (Ok(_), Some(reason)) => Err(reason.to_owned()),
            (Ok((Decision::Allow, scope, _)), None) => {
                // The reach journaled with the answer: one for the turn given once the turn
                // ended is the command's alone (`decide_scoped`).
                let turn_wide = scope != crate::permissions::Scope::Once;
                let run = runs.open.get_mut(credential).expect("a live run is open");
                run.allowed
                    .insert(host.clone(), (sources, turn_wide.then_some(turn)));
                Ok(lease(turn_wide, epoch))
            }
            (Ok((Decision::Deny { reason }, _, by)), None) => {
                // Between two turns a person's refusal is its command's alone; a card
                // nobody answered (expired, no client there) is asked again.
                if by == Some("human") && !turn_open() {
                    let run = runs.open.get_mut(credential).expect("a live run is open");
                    run.refused.insert(host.clone(), reason.clone());
                }
                Err(reason)
            }
        };
        drop(runs);
        self.changed.notify_all();
        match answer {
            Ok(lease) => told("allow", "permission", who, None).map(|()| allowed(lease)),
            Err(reason) => refused("permission", who, reason),
        }
    }
}

impl Proxy for Door {
    fn admit(&self, kernel: &str) -> Result<Box<dyn Pass>, String> {
        let port = self.proxy.listening()?;
        let mut random = [0u8; 16];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut source| source.read_exact(&mut random))
            .map_err(|error| format!("no credential could be made for it ({error})"))?;
        let credential: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        self.proxy.runs().open.insert(
            credential.clone(),
            Run {
                kernel: kernel.into(),
                live: false,
                judged: false,
                allowed: HashMap::new(),
                refused: HashMap::new(),
                generation: 0,
                waiting: 0,
                since: None,
                waited: Duration::ZERO,
                notices: Vec::new(),
            },
        );
        Ok(Box::new(TaskPass {
            proxy: Arc::clone(&self.proxy),
            command: self.command,
            credential,
            port,
        }))
    }
}

impl Pass for TaskPass {
    fn port(&self) -> u16 {
        self.port
    }

    /// Its password is a word anyone may read ([`PROXY_PASSWORD`]): git and pip want one,
    /// and a secret there would taint a cell that prints its environment.
    ///
    /// [`PROXY_PASSWORD`]: orcharness_kernel_store::redact::PROXY_PASSWORD
    fn url(&self) -> String {
        format!(
            "http://{}:{}@127.0.0.1:{}",
            self.credential,
            orcharness_kernel_store::redact::PROXY_PASSWORD,
            self.port
        )
    }

    fn cell(&self, running: bool) {
        let stopped = running
            .then(|| self.proxy.listening())
            .and_then(|port| match port {
                Ok(port) if port == self.port => None,
                Ok(_) => Some("the harness's proxy moved to another port".to_owned()),
                Err(reason) => Some(reason),
            });
        if let Some(run) = self.proxy.runs().open.get_mut(&self.credential) {
            run.live = running;
            run.judged = running
                && self
                    .command
                    .unwrap_or_else(|| self.proxy.judged.load(Ordering::SeqCst));
            run.generation += 1;
            // « Once » covers the cell or command that asked, not the next one.
            run.allowed.clear();
            run.refused.clear();
            if let Some(reason) = stopped {
                run.note(format!(
                    "No connection leaves this machine, package registries included: {reason}."
                ));
            }
        }
        self.proxy.changed.notify_all();
        // What « once » opened for the cell or command that just ended closes.
        self.proxy.revoke();
    }

    fn waited(&self) -> Duration {
        self.proxy
            .runs()
            .open
            .get(&self.credential)
            .map_or(Duration::ZERO, |run| {
                run.waited + run.since.map_or(Duration::ZERO, |since| since.elapsed())
            })
    }

    fn notices(&self) -> Vec<String> {
        self.proxy
            .runs()
            .open
            .get_mut(&self.credential)
            .map(|run| std::mem::take(&mut run.notices))
            .unwrap_or_default()
    }
}

impl Drop for TaskPass {
    fn drop(&mut self) {
        self.proxy.runs().open.remove(&self.credential);
        self.proxy.changed.notify_all();
    }
}

impl ProxyGate for Gate {
    fn knows(&self, credential: &str) -> bool {
        self.0
            .upgrade()
            .is_some_and(|proxy| proxy.runs().open.contains_key(credential))
    }

    fn allow(&self, credential: &str, host: &str, port: u16) -> Result<Allowed, String> {
        self.0
            .upgrade()
            .ok_or("the task was closed")?
            .allow(credential, host, port)
    }

    fn holds(&self, credential: &str, lease: &Lease) -> bool {
        self.0
            .upgrade()
            .is_some_and(|proxy| proxy.holds(credential, lease))
    }

    fn failed(&self, credential: &str, allowed: &Allowed, host: &str, reason: &str) {
        let Some(proxy) = self.0.upgrade() else {
            return;
        };
        // Told to the cell or command that asked while it runs, never to the one after it.
        if let Some(run) = proxy.runs().open.get_mut(credential) {
            if run.live && run.generation == allowed.generation {
                run.note(format!("Connection to {host} failed: {reason}."));
            }
        }
        // Journaled in its turn, under its kernel, even once that kernel ended.
        if let Some(harness) = proxy.harness.upgrade() {
            let _ = Harness(harness).record(
                &proxy.task,
                Some(allowed.turn),
                "kernel.connection",
                json!({ "kernel": allowed.kernel, "host": host, "port": HTTPS, "error": reason }),
            );
        }
    }
}

/// `connection` of the decision of a connection's card: it comes from a thread of its own
/// while a cell or a command runs, so a reader never takes it for the decision of the tool
/// call that waits for one.
pub(super) fn connection_of(request: &PermissionRequest) -> Option<Value> {
    (request.kind == RequestKind::HostCall && request.name == CONNECTION)
        .then(|| request.input["host"].clone())
}
