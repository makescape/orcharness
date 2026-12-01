//! One admission path for human turns and automatic mailbox turns.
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
    /// The tasks whose turn failed, for the quota relay to look at.
    relays: crate::fallback::relay::Signals,
}

impl Postman {
    pub(crate) fn new(
        harness: &Arc<Harness>,
        sessions: &Sessions,
        machine: &Arc<Machine>,
        held: Arc<Mutex<HashMap<String, Hold>>>,
    ) -> Arc<Self> {
        let postman = Arc::new(Self {
            harness: Arc::downgrade(harness),
            sessions: Arc::downgrade(sessions),
            machine: Arc::downgrade(machine),
            held,
            scheduled: Mutex::default(),
            relays: crate::fallback::relay::Signals::default(),
        });
        let weak = Arc::downgrade(&postman);
        harness.set_mail_notifier(move |task| {
            if let Some(postman) = weak.upgrade() {
                postman.notify(task);
            }
        });
        postman
    }

    pub(crate) fn relays(&self) -> &crate::fallback::relay::Signals {
        &self.relays
    }

    pub(crate) fn turn_ended(
        self: &Arc<Self>,
        task: &str,
        coordinator: Option<&str>,
        failed: bool,
    ) {
        // A preparation failure may leave the same mail pending. Retrying it
        // immediately would spin forever for an unavailable worker engine.
        self.queue_plan(coordinator.unwrap_or(task), false);
        if failed {
            // A provider's refusal may call for a relay; the relay reads the journal.
            self.relays.signal(task);
        }
        if !failed {
            self.notify(task);
        } else if let Some(harness) = self.harness.upgrade() {
            // Still reconcile the inbox, without starting another automatic attempt.
            if let Err(error) = harness.pending_mail(task) {
                eprintln!("[termorcharness] messagerie de {task} après échec : {error}");
            }
        }
        if let Some(coordinator) = coordinator {
            self.notify(coordinator);
        }
    }

    /// A user resumed a durably paused plan. Enqueue a harness command, never a turn.
    #[cfg(feature = "orchestration")]
    pub(crate) fn advance_plan(&self, task: &str) {
        self.queue_plan(task, true);
    }

    pub(crate) fn queue_plan(&self, task: &str, resumed: bool) {
        if !self
            .harness
            .upgrade()
            .is_some_and(|harness| harness.plan_auto_advance_enabled())
        {
            return;
        }
        let Some(sessions) = self.sessions.upgrade() else {
            return;
        };
        let sessions = sessions.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(session) = sessions.get(task) {
            session.advance_plan(resumed);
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

    #[cfg(feature = "orchestration")]
    pub(crate) fn defer_plan(self: &Arc<Self>, task: &str, resumed: bool) -> bool {
        let Some(machine) = self.machine.upgrade() else {
            return false;
        };
        let weak = Arc::downgrade(self);
        let id = task.to_owned();
        machine.defer_update(format!("plan:{task}:{resumed}"), move || {
            if let Some(postman) = weak.upgrade() {
                postman.queue_plan(&id, resumed);
            }
        })
    }

    fn schedule(self: &Arc<Self>, task: &str) -> Result<(), String> {
        let Some(harness) = self.harness.upgrade() else {
            return Ok(());
        };
        if !harness.mail_enabled()
            && !harness.wake_enabled()
            && !harness.rlm_enabled()
            && !harness.jobs_enabled()
        {
            return Ok(());
        }
        let Some(machine) = self.machine.upgrade() else {
            return Ok(());
        };
        let _work = machine.enter()?;
        let messages = harness.pending_mail(task).map_err(|e| e.to_string())?;
        // Finished commands of the task, which its own wake setting already allows.
        let jobs = harness
            .rlm_wake_pending(task)
            .map_err(|error| error.to_string())?;
        if messages.is_empty() && !jobs {
            return Ok(());
        }
        let worker = harness
            .mail_coordinator(task)
            .map_err(|e| e.to_string())?
            .is_some();
        let question = harness.wake_enabled() && messages.iter().any(|m| m.kind == "question");
        if !worker
            && !question
            && !jobs
            && !harness.wake_allowed(task).map_err(|e| e.to_string())?
        {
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
        if worker || question {
            return self.submit(task);
        }
        // One fixed debounce window groups concurrent completions; each callback
        // reads pending mail again, never a snapshot taken two seconds earlier.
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
