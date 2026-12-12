//! Lets a shutdown stop the daemon without racing a task that starts.
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Error returned to work arriving while the daemon is shutting down.
pub const STOPPING: &str = "the orcharness server is stopping: try again in a moment";
/// Reason shutdown was refused while sessions still own work.
pub const BUSY: &str = "sessions are working on this machine";
const ALREADY: &str = "a stop of the orcharness server is already running";

#[derive(Default)]
struct State {
    work: usize,
    closing: bool,
}

/// Calls that start work hold it shared; a shutdown takes it alone.
#[derive(Default)]
pub struct Gate {
    state: Mutex<State>,
    idle: Condvar,
}

/// A call that may start a task, in flight.
pub struct Work<'a>(&'a Gate);

/// The shutdown, reserved: dropped without exiting, it reopens the gate.
pub struct Reservation<'a>(&'a Gate);

impl Gate {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Refused once a shutdown is reserved, so nothing starts behind its check.
    pub fn enter(&self) -> Result<Work<'_>, String> {
        let mut state = self.state();
        if state.closing {
            return Err(STOPPING.into());
        }
        state.work += 1;
        Ok(Work(self))
    }

    /// Refuses new work, then waits for the calls already in flight.
    pub fn reserve(&self, wait: Duration) -> Result<Reservation<'_>, String> {
        let mut state = self.state();
        if state.closing {
            return Err(ALREADY.into());
        }
        state.closing = true;
        let (state, waited) = self
            .idle
            .wait_timeout_while(state, wait, |s| s.work > 0)
            .unwrap_or_else(|p| p.into_inner());
        let reservation = Reservation(self);
        if waited.timed_out() && state.work > 0 {
            // The reservation's drop takes the lock again.
            drop(state);
            drop(reservation);
            return Err(BUSY.into());
        }
        Ok(reservation)
    }
}

impl Drop for Work<'_> {
    fn drop(&mut self) {
        self.0.state().work -= 1;
        self.0.idle.notify_all();
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.0.state().closing = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::sync::Arc;

    #[test]
    fn a_reserved_shutdown_refuses_a_start_and_a_refusal_reopens() {
        let gate = Gate::default();
        let reservation = gate.reserve(Duration::ZERO).unwrap();
        assert_eq!(gate.enter().err().as_deref(), Some(STOPPING));
        assert!(gate.reserve(Duration::ZERO).is_err());
        drop(reservation);
        assert!(gate.enter().is_ok());
    }

    #[test]
    fn a_shutdown_waits_for_a_start_in_flight() {
        let gate = Arc::new(Gate::default());
        let work = gate.enter().unwrap();
        assert_eq!(
            gate.reserve(Duration::from_millis(20)).err().as_deref(),
            Some(BUSY)
        );
        // The timed-out reservation gave the gate back.
        drop(gate.enter().unwrap());
        let (done, finished) = channel();
        let waiting = Arc::clone(&gate);
        let shutdown = std::thread::spawn(move || {
            let reserved = waiting.reserve(Duration::from_secs(5)).is_ok();
            done.send(reserved).unwrap();
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(finished.try_recv().is_err(), "reserved while work ran");
        drop(work);
        assert!(finished.recv_timeout(Duration::from_secs(5)).unwrap());
        shutdown.join().unwrap();
    }
}
