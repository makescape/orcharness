//! The watcher of one kernel: a thread sampling its processes for its whole
//! life, which stops it beyond its memory cap and flags the running cell
//! beyond its CPU time.

use super::{Breach, KernelLimits, Meter, TICK, TICK_IDLE};
use crate::Event;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

pub(crate) struct Watch {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    limits: KernelLimits,
    meter: Mutex<Box<dyn Meter>>,
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    stop: bool,
    cell: Option<Cell>,
    /// The breach the watcher stopped the kernel for, with the cell then running (0: none).
    stopped: Option<(u64, Breach)>,
}

struct Cell {
    id: u64,
    baseline: Duration,
    flagged: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Watch {
    pub(crate) fn start(
        meter: Box<dyn Meter>,
        limits: KernelLimits,
        events: Sender<Event>,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            limits,
            meter: Mutex::new(meter),
            state: Mutex::default(),
            wake: Condvar::new(),
        });
        let watcher = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("orcharness-kernel-limits".into())
            .spawn(move || watcher.run(&events))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// From now on, CPU time counts against cell `id`.
    pub(crate) fn cell_started(&self, id: u64) {
        let baseline = lock(&self.shared.meter).sample().cpu.unwrap_or_default();
        lock(&self.shared.state).cell = Some(Cell {
            id,
            baseline,
            flagged: false,
        });
        // Out of the idle wait at once.
        self.shared.wake.notify_all();
    }

    pub(crate) fn cell_finished(&self) {
        lock(&self.shared.state).cell = None;
    }

    pub(crate) fn limit_reached(&self, id: u64) -> bool {
        let state = lock(&self.shared.state);
        state.stopped.is_some()
            || state
                .cell
                .as_ref()
                .is_some_and(|cell| cell.id == id && cell.flagged)
    }

    /// Liveness probes only need the latest sample while the channel is open.
    pub(crate) fn stop_observed(&self) -> bool {
        lock(&self.shared.state).stopped.is_some()
    }

    /// The channel may close before the next idle sample. Read the system's
    /// evidence while the process domain still exists, and retain the same
    /// cause for both the restart counter and the next cell's notice.
    pub(crate) fn stopped(&self) -> Option<(u64, Breach)> {
        let running = {
            let state = lock(&self.shared.state);
            if state.stopped.is_some() {
                return state.stopped;
            }
            state.cell.as_ref().map_or(0, |cell| cell.id)
        };
        let limit = self.shared.limits.memory?;
        let breach = memory_stop(&mut **lock(&self.shared.meter), limit)?;
        let mut state = lock(&self.shared.state);
        Some(*state.stopped.get_or_insert((running, breach)))
    }

    /// An allocation the system refused at the cap (`MemoryError` under a job).
    pub(crate) fn refused_allocation(&self) -> Option<Breach> {
        let limit = self.shared.limits.memory?;
        let mut meter = lock(&self.shared.meter);
        meter.holds_memory().then(|| Breach::Memory {
            limit_bytes: limit,
            used_bytes: meter.peak_memory().unwrap_or(limit),
        })
    }

    /// Ends the watcher, and with it any kill of its own: the caller may reap
    /// the kernel's process once this returns, its pid cannot be reused under it.
    pub(crate) fn stop(&mut self) {
        lock(&self.shared.state).stop = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    /// Kills every process of the kernel where the system can (a cgroup, a job).
    pub(crate) fn kill(&self) {
        lock(&self.shared.meter).kill();
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop();
    }
}

fn memory_stop(meter: &mut dyn Meter, limit: u64) -> Option<Breach> {
    meter.stopped_for_memory().then(|| Breach::Memory {
        limit_bytes: limit,
        used_bytes: meter.peak_memory().unwrap_or(limit),
    })
}

impl Shared {
    fn run(&self, events: &Sender<Event>) {
        loop {
            {
                let state = lock(&self.state);
                if state.stop {
                    return;
                }
                // Memory grows during cells; between them, only what one left running.
                let tick = if state.cell.is_some() {
                    TICK
                } else {
                    TICK_IDLE
                };
                let (state, _) = self
                    .wake
                    .wait_timeout(state, tick)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.stop {
                    return;
                }
            }
            let (usage, holds_memory, by_system) = {
                let mut meter = lock(&self.meter);
                let holds = meter.holds_memory();
                // A cgroup's OOM killer stopped the kernel, even between cells.
                let by_system = match (holds, self.limits.memory) {
                    (true, Some(limit)) => memory_stop(&mut **meter, limit),
                    _ => None,
                };
                (meter.sample(), holds, by_system)
            };
            // Under the lock `stop` takes: no kill once the caller may reap.
            let mut state = lock(&self.state);
            if state.stop {
                return;
            }
            let running = state.cell.as_ref().map_or(0, |cell| cell.id);
            if let Some(breach) = by_system {
                state.stopped = Some((running, breach));
                let _ = events.send(Event::Limit {
                    exec_id: running,
                    breach,
                });
                return;
            }
            if let (Some(limit), Some(used), false) =
                (self.limits.memory, usage.memory, holds_memory)
            {
                if used > limit {
                    let breach = Breach::Memory {
                        limit_bytes: limit,
                        used_bytes: used,
                    };
                    lock(&self.meter).kill();
                    state.stopped = Some((running, breach));
                    let _ = events.send(Event::Limit {
                        exec_id: running,
                        breach,
                    });
                    return;
                }
            }
            if let (Some(limit), Some(cpu), Some(cell)) =
                (self.limits.cell_cpu, usage.cpu, state.cell.as_mut())
            {
                let used = cpu.saturating_sub(cell.baseline);
                if used > limit && !cell.flagged {
                    cell.flagged = true;
                    let _ = events.send(Event::Limit {
                        exec_id: cell.id,
                        breach: Breach::Cpu {
                            limit_ms: limit.as_millis() as u64,
                            used_ms: used.as_millis() as u64,
                        },
                    });
                }
            }
        }
    }
}

#[test]
fn an_oom_before_the_next_idle_sample_is_visible_on_channel_close() {
    use super::Usage;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct SystemMeter(Arc<AtomicBool>);

    impl Meter for SystemMeter {
        fn sample(&mut self) -> Usage {
            Usage::default()
        }
        fn holds_memory(&self) -> bool {
            true
        }
        fn stopped_for_memory(&mut self) -> bool {
            self.0.load(Ordering::Acquire)
        }
        fn peak_memory(&mut self) -> Option<u64> {
            Some(257)
        }
        fn kill(&self) {
            panic!("the system already stopped the kernel");
        }
    }

    let killed = Arc::new(AtomicBool::new(false));
    let mut watch = Watch::start(
        Box::new(SystemMeter(Arc::clone(&killed))),
        KernelLimits {
            memory: Some(256),
            cell_cpu: None,
        },
        std::sync::mpsc::channel().0,
    )
    .unwrap();
    // Freeze the periodic sampler before the system records the termination.
    watch.stop();
    assert_eq!(watch.stopped(), None);
    killed.store(true, Ordering::Release);
    assert_eq!(
        watch.stopped(),
        Some((
            0,
            Breach::Memory {
                limit_bytes: 256,
                used_bytes: 257
            }
        ))
    );
}
