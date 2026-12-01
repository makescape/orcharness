//! A sign-in started from the window, and how it ended.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;

/// A sign-in in progress, reachable from the window while its thread waits.
pub struct Login {
    pub(super) cancelled: AtomicBool,
    code: Mutex<Sender<String>>,
    /// The link to open by hand, for a window that reads it from another machine.
    url: Mutex<Option<String>>,
}

impl Login {
    pub fn new() -> (Self, Receiver<String>) {
        let (code, codes) = channel();
        let login = Self {
            cancelled: AtomicBool::new(false),
            code: Mutex::new(code),
            url: Mutex::default(),
        };
        (login, codes)
    }

    pub fn set_url(&self, url: &str) {
        if let Ok(mut known) = self.url.lock() {
            *known = Some(url.to_owned());
        }
    }

    pub fn url(&self) -> Option<String> {
        self.url.lock().ok()?.clone()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn send_code(&self, code: String) -> Result<(), String> {
        self.code
            .lock()
            .map_err(|e| e.to_string())?
            .send(code)
            .map_err(|e| e.to_string())
    }
}

pub use termorcharness_rpc::accounts::LoginEnd;
