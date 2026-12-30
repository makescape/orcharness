//! A client's hold on MCP connections (step 4, issue #136): the status of each server of
//! a task, connecting or disconnecting one, and the OAuth login of a remote server,
//! started only by an explicit request (`harness_mcp_login`) and followed until done.
//!
//! A task's hub lives with its task (on its session's thread); the harness keeps a weak
//! handle on its [`Controls`] by task, so a client reads statuses and turns servers on or
//! off without waiting for a turn: the hub reads its switches on its next use. A login
//! is the harness's, not a task's: its credential is the server's (its name and URL),
//! for every task, in the store the host gave (`HarnessConfig::mcp_credentials`).
use super::super::{Harness, HarnessError, Task};
use crate::harness::shown;
use orcharness_kernel_mcp::{
    Controls, Login, LoginOptions, LoginState, Registration, ServerSpec, Status, WeakControls,
};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Logins kept after they ended, for a client that asks how one went.
const ENDED_LOGINS_KEPT: Duration = Duration::from_secs(10 * 60);
/// Longest wait for a cancelled login to say it ended.
const CANCEL_WAIT: Duration = Duration::from_secs(5);

/// The MCP connections of open tasks and the logins under way.
#[derive(Default)]
pub(crate) struct McpRuntime {
    tasks: Mutex<HashMap<String, WeakControls>>,
    /// Every hub there is, a task's or not: what stops a server wherever it runs.
    hubs: Mutex<Vec<WeakControls>>,
    logins: Mutex<BTreeMap<u64, Started>>,
    next_login: AtomicU64,
}

struct Started {
    server: String,
    scope: String,
    registration: Registration,
    /// Shared: a paste waits for its exchange outside the lock.
    login: Arc<Login>,
    at: Instant,
}

impl McpRuntime {
    /// Keeps a hold on a hub just built.
    pub(crate) fn watch(&self, controls: &Controls) {
        let mut hubs = self.hubs.lock().unwrap_or_else(|e| e.into_inner());
        hubs.retain(|hub| hub.upgrade().is_some());
        hubs.push(controls.downgrade());
    }

    /// Ends every server and every sign-in under way of `scope`, wherever they are, and waits
    /// until they are stopped, `limit` at most.
    pub(in crate::harness) fn cut(&self, scope: &str, limit: Duration) {
        let deadline = Instant::now() + limit;
        for started in self
            .logins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            if started.scope == scope {
                started.login.cancel();
            }
        }
        let hubs: Vec<Controls> = {
            let hubs = self.hubs.lock().unwrap_or_else(|e| e.into_inner());
            hubs.iter().filter_map(WeakControls::upgrade).collect()
        };
        let mut cut: Vec<(Controls, String)> = Vec::new();
        for hub in hubs {
            for server in hub.of_scope(scope) {
                hub.cut(&server);
                cut.push((hub.clone(), server));
            }
        }
        while !cut.is_empty() && Instant::now() < deadline {
            cut.retain(|(hub, server)| !hub.gone(server));
            if !cut.is_empty() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        orcharness_kernel_mcp::finish_cleanups(deadline.saturating_duration_since(Instant::now()));
    }

    /// `controls` are now `task`'s (its hub was built again).
    pub(crate) fn register(&self, task: &str, controls: &Controls) {
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        tasks.retain(|_, weak| weak.upgrade().is_some());
        tasks.insert(task.to_owned(), controls.downgrade());
    }

    fn controls(&self, task: &str) -> Result<Controls, HarnessError> {
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(task)
            .and_then(WeakControls::upgrade)
            .ok_or_else(|| HarnessError::Mcp(format!("task {task} has no open MCP server")))
    }
}

/// A server of a task and its status, projected for a display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpServerStatus {
    /// Stable identifier shared with the server catalog and journal events.
    pub id: String,
    /// Display name projected through the secret redactor.
    pub name: String,
    /// Current task-local connection status.
    pub status: Status,
}

/// A login as a client follows it: the URL to open, then its state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpLoginView {
    /// Identifier used by the client to look up, complete or cancel this login.
    pub login: u64,
    /// Display name of the server requesting credentials.
    pub server: String,
    /// The authorization URL: the client opens it (or shows it); the harness never does.
    pub url: String,
    /// Where the browser comes back; a user whose browser cannot reach this machine
    /// pastes the URL it lands on (`harness_mcp_login_paste`).
    pub redirect_uri: String,
    /// How OAuth selected or registered its client.
    pub registration: Registration,
    /// Current outcome of this login attempt, with any error redacted.
    pub state: LoginState,
}

/// `status` with its error projected: masked then on one line.
pub(super) fn projected(status: Status) -> Status {
    match status {
        Status::Failed { error } => Status::Failed {
            error: shown::text(&error),
        },
        Status::NeedsAuth { error } => Status::NeedsAuth {
            error: shown::text(&error),
        },
        other => other,
    }
}

fn view(id: u64, started: &Started) -> McpLoginView {
    let state = match started.login.state() {
        LoginState::Failed { error } => LoginState::Failed {
            error: shown::text(&error),
        },
        other => other,
    };
    McpLoginView {
        login: id,
        server: shown::text(&started.server),
        url: started.login.url().to_owned(),
        redirect_uri: started.login.redirect_uri().to_owned(),
        registration: started.registration,
        state,
    }
}

fn server_name<'a>(
    controls: &Controls,
    reference: &'a str,
) -> Result<std::borrow::Cow<'a, str>, HarnessError> {
    if !reference.starts_with("mcp:") {
        return Ok(reference.into());
    }
    controls
        .statuses()
        .into_iter()
        .find(|(name, _)| super::matches_server(name, reference))
        .map(|(name, _)| name.into())
        .ok_or_else(|| HarnessError::Mcp(format!("no server {reference} in this task")))
}

impl Harness {
    /// The status of each MCP server of `task`.
    pub fn mcp_statuses(&self, task: &str) -> Result<Vec<McpServerStatus>, HarnessError> {
        Ok(self
            .mcp
            .controls(task)?
            .statuses()
            .into_iter()
            .map(|(name, status)| McpServerStatus {
                id: super::server_id(&name),
                name: shown::text(&name),
                status: projected(status),
            })
            .collect())
    }

    /// Turns `server` of `task` on again and clears its failures: the next call connects
    /// it at once. Works during a turn: it only turns the hub's switch. Between turns,
    /// the host then connects it on the task's thread ([`Harness::mcp_connect_now`]).
    pub fn mcp_connect(&self, task: &str, server: &str) -> Result<Status, HarnessError> {
        let controls = self.mcp.controls(task)?;
        let name = server_name(&controls, server)?;
        let status = controls.connect(&name).map_err(HarnessError::Mcp)?;
        Ok(projected(status))
    }

    /// Connects `server` of `task` now, as its next call would (issue #156): within its
    /// startup bound, then its tools listed within its catalog bound; its status after it
    /// (`connected`, `failed`, `needs_auth`), each change journaled (`mcp.status`) as any
    /// connection's. Run by the task's thread between two turns, on the task's own hub:
    /// [`Harness::mcp_connect`] turned it on first. A Stop or a close raised after the
    /// host accepted the request (`since`, as for [`Harness::mcp_prompts`]) ends it; the
    /// server's status then stays (`pending`), and its next use connects it.
    pub fn mcp_connect_now(
        &self,
        task: &mut Task,
        since: Option<u64>,
        server: &str,
    ) -> Result<Status, HarnessError> {
        let stopped = super::prompts::request_stop(task, since);
        let hub = task
            .mcp
            .as_mut()
            .ok_or_else(|| HarnessError::Mcp(format!("task {} has no MCP server", task.id)))?;
        let name = server_name(&hub.controls(), server)?;
        // Asked by the user from the window, by its name: this start needs no other yes.
        hub.approve(&name);
        // Its error is its status: told below, journaled with the events.
        let _ = hub.tools(Some(&name), &stopped);
        for (kind, payload) in self.shown_mcp_events(&task.id, hub) {
            self.record(&task.id, None, kind, payload)?;
        }
        let status = hub
            .controls()
            .status(&name)
            .ok_or_else(|| HarnessError::Mcp(format!("no server {server} in this task")))?;
        Ok(projected(status))
    }

    /// Turns `server` of `task` off for the task: its connection is dropped on the hub's
    /// next use, and no call reaches it until `mcp_connect`.
    pub fn mcp_disconnect(&self, task: &str, server: &str) -> Result<Status, HarnessError> {
        let controls = self.mcp.controls(task)?;
        let name = server_name(&controls, server)?;
        let status = controls.disconnect(&name).map_err(HarnessError::Mcp)?;
        Ok(projected(status))
    }

    /// Turns each of `servers` of `task` off before its first turn (`mcpDisabled` of
    /// `harness_start`, issue #159), as [`Harness::mcp_disconnect`] does; a name the task
    /// does not have is ignored. Each change is journaled now (`mcp.status`). `true` when
    /// the engine already got native tools of one of them (`codemode: false`, a prepared
    /// session's): it must start again so that it no longer offers them.
    pub fn mcp_turn_off(&self, task: &mut Task, servers: &[String]) -> Result<bool, HarnessError> {
        let Some(hub) = task.mcp.as_mut() else {
            return Ok(false);
        };
        let controls = hub.controls();
        let native: Vec<String> = servers
            .iter()
            .filter_map(|reference| server_name(&controls, reference).ok())
            .map(std::borrow::Cow::into_owned)
            .filter(|server| controls.disconnect(server).is_ok())
            .filter(|server| {
                controls
                    .server(server)
                    .is_some_and(|s| s.codemode == Some(false))
            })
            .collect();
        for (kind, payload) in self.shown_mcp_events(&task.id, hub) {
            self.record(&task.id, None, kind, payload)?;
        }
        Ok(!native.is_empty()
            && (task.native_resources
                || task
                    .native_mcp
                    .values()
                    .any(|(server, _)| native.contains(server))))
    }

    /// The remote server `name`: of `task` when given, else one of the user's (as the
    /// probe finds it, `source` picking among the rows of one name). A task holds one
    /// server per name: a source there is refused. `logout`: only the credential's key
    /// must match among the rows of one name ([`Harness::user_server`]).
    fn remote_server(
        &self,
        name: &str,
        task: Option<&str>,
        source: Option<&str>,
        logout: bool,
    ) -> Result<ServerSpec, HarnessError> {
        let spec =
            match (task, source) {
                (Some(_), Some(_)) => return Err(HarnessError::Mcp(
                    "the source can only be chosen outside a task: a task has one server per name"
                        .into(),
                )),
                (Some(task), None) => {
                    let controls = self.mcp.controls(task)?;
                    let actual = server_name(&controls, name)?;
                    controls.server(&actual).ok_or_else(|| {
                        HarnessError::Mcp(format!("no server {name} in this task"))
                    })?
                }
                (None, None) if self.extension_server(name).is_some() => self
                    .extension_server(name)
                    .unwrap_or_else(|| Err("no such server".into()))
                    .map_err(HarnessError::Mcp)?,
                (None, source) => self.user_server(name, source, logout)?,
            };
        match spec.url {
            Some(_) => Ok(spec),
            None => Err(HarnessError::Mcp(format!(
                "{name}: a stdio server has no OAuth sign-in"
            ))),
        }
    }

    fn credentials(
        &self,
    ) -> Result<&Arc<dyn orcharness_kernel_mcp::CredentialStore>, HarnessError> {
        self.config.mcp_credentials.as_ref().ok_or_else(|| {
            HarnessError::Mcp("no credential vault: OAuth sign-in is not possible here".into())
        })
    }

    /// Starts the OAuth login of the remote server `name` (of `task`, or the user's):
    /// returns the URL to open. Nothing else starts a login.
    pub fn mcp_login(
        &self,
        name: &str,
        task: Option<&str>,
        source: Option<&str>,
    ) -> Result<McpLoginView, HarnessError> {
        self.mcp_login_for_connection(name, task, source, None)
    }

    /// Starts a login that ends when its client connection closes.
    pub fn mcp_login_for_connection(
        &self,
        name: &str,
        task: Option<&str>,
        source: Option<&str>,
        disconnected: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<McpLoginView, HarnessError> {
        let spec = self.remote_server(name, task, source, false)?;
        let store = self.credentials()?.clone();
        let options = LoginOptions {
            client_metadata_url: self.config.mcp_client_metadata_url.clone(),
            ..LoginOptions::default()
        };
        let (login, registration) = Login::start_for_connection(
            &spec,
            store,
            self.config.mcp_tls.clone(),
            options,
            disconnected,
        )
        .map_err(|e| HarnessError::Mcp(shown::text(&e)))?;
        let id = self.mcp.next_login.fetch_add(1, Ordering::SeqCst) + 1;
        let started = Started {
            server: spec.name.clone(),
            scope: spec.credential_scope.clone(),
            registration,
            login: Arc::new(login),
            at: Instant::now(),
        };
        let shown = view(id, &started);
        let mut logins = self.mcp.logins.lock().unwrap_or_else(|e| e.into_inner());
        logins.retain(|_, kept| {
            kept.login.state() == LoginState::Waiting || kept.at.elapsed() < ENDED_LOGINS_KEPT
        });
        logins.insert(id, started);
        drop(logins);
        self.journal.append(
            "",
            None,
            "mcp.login",
            serde_json::json!({ "server": shown.server, "serverId": super::server_id(&spec.name) }),
        )?;
        Ok(shown)
    }

    fn with_login<T>(
        &self,
        id: u64,
        act: impl FnOnce(&Started) -> Result<T, HarnessError>,
    ) -> Result<T, HarnessError> {
        let logins = self.mcp.logins.lock().unwrap_or_else(|e| e.into_inner());
        let started = logins
            .get(&id)
            .ok_or_else(|| HarnessError::Mcp(format!("no login {id}")))?;
        act(started)
    }

    /// Reads a snapshot of a previously started login by its attempt ID.
    pub fn mcp_login_status(&self, id: u64) -> Result<McpLoginView, HarnessError> {
        self.with_login(id, |started| Ok(view(id, started)))
    }

    /// Takes the return URL a user pasted: held to the callback's checks. A URL of
    /// another login is refused, and the login keeps waiting.
    pub fn mcp_login_paste(&self, id: u64, url: &str) -> Result<McpLoginView, HarnessError> {
        // The exchange may take a while: done outside the lock.
        let login = self.with_login(id, |started| Ok(started.login.clone()))?;
        login
            .paste(url)
            .map_err(|e| HarnessError::Mcp(shown::text(&e)))?;
        self.mcp_login_status(id)
    }

    /// Cancels a pending login and returns the state after signaling its callback thread.
    pub fn mcp_login_cancel(&self, id: u64) -> Result<McpLoginView, HarnessError> {
        self.with_login(id, |started| {
            started.login.cancel();
            Ok(())
        })?;
        // The login's thread writes its end within its next pass, later on a busy machine.
        let limit = Instant::now() + CANCEL_WAIT;
        while self.with_login(id, |started| Ok(started.login.state()))? == LoginState::Waiting
            && Instant::now() < limit
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.mcp_login_status(id)
    }

    /// Removes the stored credential of the remote server `name` (of `task`, or the
    /// user's): whether there was one. Connected tasks keep their connection until the
    /// server refuses it.
    pub fn mcp_logout(
        &self,
        name: &str,
        task: Option<&str>,
        source: Option<&str>,
    ) -> Result<bool, HarnessError> {
        let spec = self.remote_server(name, task, source, true)?;
        let removed = orcharness_kernel_mcp::logout(&**self.credentials()?, &spec)
            .map_err(|e| HarnessError::Mcp(shown::text(&e)))?;
        self.journal.append(
            "",
            None,
            "mcp.logout",
            serde_json::json!({ "server": shown::text(&spec.name), "serverId": super::server_id(&spec.name), "removed": removed }),
        )?;
        Ok(removed)
    }
}
