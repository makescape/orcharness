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
    /// ChatGPT's sign-in by device code: its URL and the code to type there.
    device_code: Mutex<Option<DeviceCode>>,
}

impl Login {
    pub fn new() -> (Self, Receiver<String>) {
        let (code, codes) = channel();
        let login = Self {
            cancelled: AtomicBool::new(false),
            code: Mutex::new(code),
            url: Mutex::default(),
            device_code: Mutex::default(),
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

    pub fn set_device_code(&self, url: &str, code: &str) {
        if let Ok(mut known) = self.device_code.lock() {
            *known = Some(DeviceCode {
                url: url.to_owned(),
                code: code.to_owned(),
            });
        }
    }

    pub fn device_code(&self) -> Option<DeviceCode> {
        self.device_code.lock().ok()?.clone()
    }

    /// The link and the code are spent once the sign-in is authorized, while the
    /// account stays reserved for the checks that follow.
    pub fn clear_prompt(&self) {
        if let Ok(mut url) = self.url.lock() {
            *url = None;
        }
        if let Ok(mut code) = self.device_code.lock() {
            *code = None;
        }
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

pub use termorcharness_rpc::accounts::{DeviceCode, LoginEnd};
