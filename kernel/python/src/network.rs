//! What a task's kernel in Auto reaches of the network on macOS: servers of its own on
//! this machine, and the host's proxy. Linux and Windows kernels have none of it.
//!
//! One [`KernelNetwork`] serves a task's kernel and its background commands. The ports of
//! other programs are read once, when the first of them starts, so that a server or a
//! container the task opens later stays within its reach; the engine, started before the
//! first cell, has its own ports in the list. Under Seatbelt only the denial of each port
//! holds them, and Apple documents none of it: each is tried once under the kernel's own
//! profile, and one that answers closes the loopback.

use crate::KernelConfig;
use orcharness_kernel_sandbox::{self as sandbox, LocalNetwork, SandboxProfile};
use serde::Serialize;
use std::fmt::Debug;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The host's proxy, the one way off the machine of a confined kernel.
pub trait Proxy: Send + Sync + Debug {
    /// A pass for the kernel process of `kernel` (its task id), or why it gets none.
    fn admit(&self, kernel: &str) -> Result<Box<dyn Pass>, String>;
}

/// One kernel process's way through the proxy. Dropped with it: its credential opens
/// nothing any more, and the cards it raised are withdrawn.
pub trait Pass: Send {
    /// The proxy's port on 127.0.0.1.
    fn port(&self) -> u16;
    /// Its URL, this kernel's credential included.
    fn url(&self) -> String;
    /// A cell starts, or it ended and nothing it asked for waits any more.
    fn cell(&self, running: bool);
    /// How long this kernel has waited for a person's answer so far: a cell's time limit
    /// does not count it.
    fn waited(&self) -> Duration;
    /// What the model must know of the proxy since the last call: the connections it
    /// refused, whose reason most programs do not print.
    fn notices(&self) -> Vec<String>;
}

/// The network of a task's kernels ([`KernelConfig::network`]).
#[derive(Debug, Clone, Default)]
pub struct KernelNetwork {
    proxy: Option<Arc<dyn Proxy>>,
    /// The ports other programs listened on when the first kernel started, or why they
    /// are not known.
    closed: Arc<OnceLock<Result<Vec<u16>, String>>>,
}

/// What a kernel was given of the network, for `kernel.started`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkReport {
    /// The proxy's port on 127.0.0.1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<u16>,
    /// The ports closed to the kernel, which may listen on any other and reach it; absent
    /// when it has no loopback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_ports: Option<Vec<u16>>,
    /// What it was refused, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<String>,
}

/// The network of one kernel process, from its launch to its end.
pub(crate) struct Access {
    pub local: LocalNetwork,
    pub pass: Option<Box<dyn Pass>>,
    refused: Vec<String>,
}

impl KernelNetwork {
    /// `proxy`: `None` leaves the kernel no way off the machine.
    pub fn new(proxy: Option<Arc<dyn Proxy>>) -> Self {
        Self {
            proxy,
            closed: Arc::default(),
        }
    }

    /// The same network, its closed ports included, through another door of the proxy.
    pub fn through(&self, proxy: Arc<dyn Proxy>) -> Self {
        Self {
            proxy: Some(proxy),
            closed: Arc::clone(&self.closed),
        }
    }

    /// The network of the kernel about to start under `profile`, which gets it.
    pub(crate) fn open(&self, kernel: &str, python: &Path, profile: &mut SandboxProfile) -> Access {
        let mut refused = Vec::new();
        let pass = match self.proxy.as_ref().map(|proxy| proxy.admit(kernel)) {
            Some(Ok(pass)) => Some(pass),
            Some(Err(reason)) => {
                refused.push(format!(
                    "No connection leaves this machine, package registries included: {reason}."
                ));
                None
            }
            None => None,
        };
        let proxy = pass.as_ref().map(|pass| pass.port());
        let closed = self.closed.get_or_init(|| {
            let mut ports = listening()?;
            // The task's own proxy listens already: it is what the kernel must reach.
            ports.retain(|port| Some(*port) != proxy);
            profile.local = Some(LocalNetwork {
                proxy,
                closed_ports: Some(ports.clone()),
            });
            keeps_closed(python, profile, &ports)?;
            Ok(ports)
        });
        let closed_ports = match closed {
            Ok(ports) => Some(ports.clone()),
            Err(reason) => {
                refused.push(format!(
                    "Local servers are off for this session, none can be started nor reached: {reason}."
                ));
                None
            }
        };
        let local = LocalNetwork {
            proxy,
            closed_ports,
        };
        profile.local = Some(local.clone());
        Access {
            local,
            pass,
            refused,
        }
    }
}

impl Access {
    pub fn report(&self) -> NetworkReport {
        NetworkReport {
            proxy: self.local.proxy,
            closed_ports: self.local.closed_ports.clone(),
            refused: self.refused.clone(),
        }
    }

    /// For the model, once each: what the kernel was refused at its start, then what the
    /// proxy refused since.
    pub fn notices(&mut self) -> Vec<String> {
        let mut notices = std::mem::take(&mut self.refused);
        notices.extend(self.pass.iter().flat_map(|pass| pass.notices()));
        notices
    }

    pub fn waited(&self) -> Duration {
        self.pass
            .as_ref()
            .map_or(Duration::ZERO, |pass| pass.waited())
    }

    pub fn cell(&self, running: bool) {
        if let Some(pass) = &self.pass {
            pass.cell(running);
        }
    }
}

impl KernelConfig {
    /// The network this kernel gets, if any: a confined kernel that writes, under
    /// Seatbelt. A read-only one (Plan, a sub-agent, a reviewer) never has any, whatever
    /// configuration it was made from.
    pub(crate) fn network_granted(&self) -> Option<&KernelNetwork> {
        self.network
            .as_ref()
            .filter(|_| self.sandboxed && !self.read_only && sandbox::backend() == Some("seatbelt"))
    }
}

#[cfg(target_os = "macos")]
fn listening() -> Result<Vec<u16>, String> {
    orcharness_kernel_platform::ports::listening_ports()
        .map_err(|reason| format!("the ports other programs use could not be read ({reason})"))
}

#[cfg(not(target_os = "macos"))]
fn listening() -> Result<Vec<u16>, String> {
    Err("macOS only".into())
}

/// Prints the first port of its arguments that the sandbox does not refuse, then `done`.
const PROBE: &str = r#"
import socket, sys
for port in sys.argv[1:]:
    for family, address in ((socket.AF_INET, "127.0.0.1"), (socket.AF_INET6, "::1")):
        with socket.socket(family) as attempt:
            attempt.settimeout(1)
            try:
                attempt.connect((address, int(port)))
            except PermissionError:
                continue
            except OSError:
                pass
            sys.exit(print(port))
print("done")
"#;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Tries each of `closed` once from inside `profile`, by the kernel's own Python.
fn keeps_closed(python: &Path, profile: &SandboxProfile, closed: &[u16]) -> Result<(), String> {
    if closed.is_empty() {
        return Ok(());
    }
    let failed = |reason: String| {
        format!("whether the ports other programs use are closed could not be checked ({reason})")
    };
    let mut arguments = vec!["-I".to_owned(), "-c".into(), PROBE.into()];
    arguments.extend(closed.iter().map(u16::to_string));
    let mut child = sandbox::command(python, &arguments, profile)
        .map_err(|error| failed(error.to_string()))?
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| failed(error.to_string()))?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    // A few bytes at most: they fit the pipe, read once the child ended.
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = child.kill();
    let output = child
        .wait_with_output()
        .map_err(|error| failed(error.to_string()))?;
    match String::from_utf8_lossy(&output.stdout).trim() {
        "done" => Ok(()),
        "" => Err(failed("the check did not end".into())),
        port => Err(format!(
            "the sandbox of this macOS does not keep port {port}, which another program uses, closed"
        )),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn profile(dir: &Path, python: &Path, local: LocalNetwork) -> SandboxProfile {
        SandboxProfile {
            writable: vec![dir.to_path_buf()],
            writable_siblings: Vec::new(),
            write_denied: Vec::new(),
            git_protected: Vec::new(),
            windows_guard: false,
            linux_absent_guard: None,
            readable: crate::python_prefix(python),
            denied: sandbox::default_denied_roots(),
            services: sandbox::Services::None,
            loopback_ports: Vec::new(),
            local: Some(local),
        }
    }

    /// No list, no loopback: the kernel starts all the same, its proxy open, and the model
    /// is told why, once per kernel.
    #[test]
    fn without_the_list_of_ports_nothing_local_opens_and_the_reason_is_told() {
        #[derive(Debug)]
        struct Listening;
        struct Open;
        impl Proxy for Listening {
            fn admit(&self, _: &str) -> Result<Box<dyn Pass>, String> {
                Ok(Box::new(Open))
            }
        }
        impl Pass for Open {
            fn port(&self) -> u16 {
                4321
            }
            fn url(&self) -> String {
                String::new()
            }
            fn cell(&self, _: bool) {}
            fn waited(&self) -> Duration {
                Duration::ZERO
            }
            fn notices(&self) -> Vec<String> {
                Vec::new()
            }
        }
        let network = KernelNetwork {
            proxy: Some(Arc::new(Listening)),
            closed: Arc::new(OnceLock::from(Err("netstat did not answer".to_owned()))),
        };
        let dir = tempfile::tempdir().unwrap();
        let python = Path::new("/usr/bin/true");
        let mut given = profile(dir.path(), python, LocalNetwork::default());
        let mut access = network.open("t", python, &mut given);
        let expected = LocalNetwork {
            proxy: Some(4321),
            closed_ports: None,
        };
        assert_eq!(given.local.as_ref(), Some(&expected));
        assert!(!sandbox::seatbelt_policy(&given)
            .unwrap()
            .contains("localhost:*"));
        assert!(access.report().refused[0].contains("netstat did not answer"));
        let told = access.notices();
        assert!(told.len() == 1 && told[0].contains("Local servers are off"));
        assert!(access.notices().is_empty());
    }

    /// The check fails when a port it is told is closed answers, or is only free: a
    /// refusal by the sandbox is the one good answer.
    #[test]
    fn a_closed_port_that_answers_is_found_before_the_kernel_starts() {
        if !sandbox::testing::seatbelt_or_skip() {
            return;
        }
        let python = crate::find_python().expect("Python 3");
        let dir = tempfile::tempdir().unwrap();
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = held.local_addr().unwrap().port();
        let closing = |closed: Vec<u16>| {
            profile(
                dir.path(),
                &python,
                LocalNetwork {
                    proxy: None,
                    closed_ports: Some(closed),
                },
            )
        };
        assert_eq!(
            keeps_closed(&python, &closing(vec![9, port]), &[9, port]),
            Ok(())
        );
        // The denial of this port went missing: held by another program, then by none.
        let error = keeps_closed(&python, &closing(vec![9]), &[9, port]).unwrap_err();
        assert!(error.contains(&format!("port {port}")), "{error}");
        drop(held);
        assert!(keeps_closed(&python, &closing(vec![9]), &[9, port]).is_err());
        // A probe that cannot run says so: it proves nothing.
        let missing = Path::new("/usr/bin/no-such-python");
        let error = keeps_closed(missing, &closing(vec![port]), &[port]).unwrap_err();
        assert!(error.contains("could not be checked"), "{error}");
    }
}
