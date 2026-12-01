//! Wakes an idle task when its own background commands finish (`kernel.jobs`).
use crate::hub::TaskState;
use crate::reset::gate::Machine;
use crate::sessions::Hold;
use crate::workers::Sessions;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use termorcharness_core::Harness;

pub(crate) struct Postman {
    harness: Weak<Harness>,
    sessions: Weak<Mutex<HashMap<String, crate::session::Session>>>,
    machine: Weak<Machine>,
    held: Arc<Mutex<HashMap<String, Hold>>>,
    scheduled: Mutex<HashSet<String>>,
    /// RETIRED(wp6): the quota relay is gone; nothing signals here any more.
    relays: crate::fallback::relay::Signals,
}

impl Postman {
    pub(crate) fn new(
        harness: &Arc<Harness>,
        sessions: &Sessions,
        machine: &Arc<Machine>,
        held: Arc<Mutex<HashMap<String, Hold>>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            harness: Arc::downgrade(harness),
            sessions: Arc::downgrade(sessions),
            machine: Arc::downgrade(machine),
            held,
            scheduled: Mutex::default(),
            relays: crate::fallback::relay::Signals::default(),
        })
    }

    /// RETIRED(wp6): the quota relay is gone; kept while its module still reads it.
    #[allow(dead_code)]
    pub(crate) fn relays(&self) -> &crate::fallback::relay::Signals {
        &self.relays
    }

    pub(crate) fn turn_ended(self: &Arc<Self>, task: &str, failed: bool) {
        // A failed turn never starts another automatic attempt by itself: retrying it
        // immediately could spin forever for an unavailable engine.
        if !failed {
            self.notify(task);
        }
    }

    pub(crate) fn notify(self: &Arc<Self>, task: &str) {
        loop {
            match self.schedule(task) {
                Ok(()) => return,
                Err(error) if error == crate::reset::gate::UPDATING => {
                    let Some(machine) = self.machine.upgrade() else {
                        return;
                    };
                    let weak = Arc::downgrade(self);
                    let id = task.to_owned();
                    if machine.defer_update(format!("mail:{task}"), move || {
                        if let Some(postman) = weak.upgrade() {
                            postman.notify(&id);
                        }
                    }) {
                        return;
                    }
                }
                Err(error) => {
                    eprintln!("[termorcharness] messagerie de {task} : {error}");
                    return;
                }
            }
        }
    }

    fn schedule(self: &Arc<Self>, task: &str) -> Result<(), String> {
        let Some(harness) = self.harness.upgrade() else {
            return Ok(());
        };
        if !harness.jobs_enabled() {
            return Ok(());
        }
        let Some(machine) = self.machine.upgrade() else {
            return Ok(());
        };
        let _work = machine.enter()?;
        // Finished commands of the task, which its own wake setting already allows.
        let jobs = harness
            .rlm_wake_pending(task)
            .map_err(|error| error.to_string())?;
        if !jobs {
            return Ok(());
        }
        let Some(sessions) = self.sessions.upgrade() else {
            return Ok(());
        };
        {
            let sessions = sessions.lock().unwrap_or_else(|p| p.into_inner());
            if !sessions
                .get(task)
                .is_some_and(|s| s.view().state == TaskState::Idle)
            {
                return Ok(());
            }
        }
        // One fixed debounce window groups concurrent completions; each callback
        // reads the journal again, never a snapshot taken two seconds earlier.
        if !self
            .scheduled
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(task.into())
        {
            return Ok(());
        }
        let postman = Arc::clone(self);
        let task = task.to_owned();
        let queued = task.clone();
        if let Err(error) = machine.spawn("termorcharness-mail", move |machine| {
            let stopped = machine.wait(Duration::from_secs(2));
            postman
                .scheduled
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&queued);
            if !stopped {
                if let Err(error) = postman.submit(&queued) {
                    if error == crate::reset::gate::UPDATING {
                        postman.notify(&queued);
                    } else {
                        eprintln!("[termorcharness] réveil de {queued} : {error}");
                    }
                }
            }
        }) {
            self.scheduled
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&task);
            return Err(error);
        }
        Ok(())
    }

    fn submit(&self, task: &str) -> Result<(), String> {
        let Some(machine) = self.machine.upgrade() else {
            return Ok(());
        };
        let _work = machine.enter()?;
        let Some(sessions) = self.sessions.upgrade() else {
            return Ok(());
        };
        let sessions = sessions.lock().unwrap_or_else(|p| p.into_inner());
        if self
            .held
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(task)
        {
            return Ok(());
        }
        if let Some(session) = sessions.get(task) {
            session.deliver()?;
        }
        Ok(())
    }
}

impl crate::HarnessHost {
    pub fn wake_set(&self, task_id: &str, on: bool) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        ready
            .harness
            .set_wake(task_id, on)
            .map_err(|e| e.to_string())?;
        if on {
            ready.postman.notify(task_id);
        }
        Ok(())
    }
}
