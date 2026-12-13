//! A sign-in started from the window, and how it ended.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

/// A sign-in in progress, reachable from the window while its thread waits.
pub struct Login {
    pub(super) cancelled: AtomicBool,
    pub(crate) connection_closed: Option<Arc<AtomicBool>>,
    pub(crate) method: Option<orcharness_rpc::accounts::LoginMethod>,
    code: Mutex<Sender<String>>,
    prompt: Mutex<Option<Prompt>>,
}

/// One publication point for both RPC reads. A device code never exists without its link.
enum Prompt {
    Browser(String),
    Device(DeviceCode),
}

impl Login {
    /// Creates a sign-in state and the receiver for a code entered by its client.
    pub fn new() -> (Self, Receiver<String>) {
        let (code, codes) = channel();
        let login = Self {
            cancelled: AtomicBool::new(false),
            connection_closed: None,
            method: None,
            code: Mutex::new(code),
            prompt: Mutex::default(),
        };
        (login, codes)
    }

    /// Publishes the current browser sign-in URL.
    pub fn set_url(&self, url: &str) {
        if let Ok(mut prompt) = self.prompt.lock() {
            if !self.is_cancelled() {
                *prompt = Some(Prompt::Browser(url.to_owned()));
            }
        }
    }

    /// Returns the sign-in URL currently offered to the client.
    pub fn url(&self) -> Option<String> {
        match self.prompt.lock().ok()?.as_ref()? {
            Prompt::Browser(url) => Some(url.clone()),
            Prompt::Device(device) => Some(device.url.clone()),
        }
    }

    /// Publishes the device verification URL and its user code.
    pub fn set_device_code(&self, url: &str, code: &str) {
        if let Ok(mut prompt) = self.prompt.lock() {
            if !self.is_cancelled() {
                *prompt = Some(Prompt::Device(DeviceCode {
                    url: url.to_owned(),
                    code: code.to_owned(),
                }));
            }
        }
    }

    /// Returns the currently published device sign-in instructions.
    pub fn device_code(&self) -> Option<DeviceCode> {
        match self.prompt.lock().ok()?.as_ref()? {
            Prompt::Device(device) => Some(device.clone()),
            Prompt::Browser(_) => None,
        }
    }

    /// The link and the code are spent once the sign-in is authorized, while the
    /// account stays reserved for the checks that follow.
    pub fn clear_prompt(&self) {
        if let Ok(mut prompt) = self.prompt.lock() {
            *prompt = None;
        }
    }

    /// Signals the sign-in operation to stop.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.clear_prompt();
    }

    /// Whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// Delivers a user-entered code to the ongoing sign-in.
    pub fn send_code(&self, code: String) -> Result<(), String> {
        self.code
            .lock()
            .map_err(|e| e.to_string())?
            .send(code)
            .map_err(|e| e.to_string())
    }
}

pub use orcharness_rpc::accounts::{DeviceCode, LoginEnd};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_prompt_is_published_and_retired_as_one_value() {
        let (login, _) = Login::new();
        let page = "https://auth.openai.com/codex/device";
        login.set_device_code(page, "TEST-ONLY");
        assert_eq!(login.url().as_deref(), Some(page));
        assert_eq!(login.device_code().unwrap().url, page);
        std::thread::scope(|scope| {
            scope.spawn(|| login.clear_prompt());
            if login.url().is_none() {
                assert!(login.device_code().is_none());
            }
        });
        assert!(login.url().is_none() && login.device_code().is_none());
    }

    #[test]
    fn cancelled_sign_in_never_serves_a_late_prompt() {
        let (login, _) = Login::new();
        login.set_url("https://claude.ai/login");
        login.cancel();
        assert!(login.url().is_none());
        login.set_device_code("https://auth.openai.com/codex/device", "TEST-ONLY");
        assert!(login.url().is_none() && login.device_code().is_none());
    }
}
