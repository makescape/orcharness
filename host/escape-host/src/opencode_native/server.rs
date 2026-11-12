//! OpenCode 2 HTTP server ownership. Never follows redirects with credentials.
use super::settings::{self, Settings};
use escape_core::engine_env::SecretValue;
use serde_json::Value;
use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, LazyLock, Mutex, Weak},
    time::{Duration, Instant},
};
static SERVERS: LazyLock<Mutex<HashMap<String, Weak<Server>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
pub struct Server {
    data: PathBuf,
    ledger: Option<(PathBuf, String)>,
    owned_pid: Option<u32>,
    pub base: String,
    pub password: SecretValue,
    pub client: reqwest::blocking::Client,
    child: Mutex<Option<Child>>,
}
impl Server {
    pub fn acquire(data: &Path, s: &Settings) -> Result<Arc<Self>, String> {
        if !s.enabled {
            return Err("OpenCode est désactivé dans Fournisseurs".into());
        }
        let key = format!("{}:{}", data.display(), settings::profile(s)?);
        let mut servers = SERVERS
            .lock()
            .map_err(|_| "registre des serveurs OpenCode verrouillé")?;
        servers.retain(|_, v| v.strong_count() > 0);
        if let Some(server) = servers.get(&key).and_then(Weak::upgrade) {
            if server.running() {
                return Ok(server);
            }
        }
        let server = Arc::new(Self::start(data, s)?);
        servers.insert(key, Arc::downgrade(&server));
        Ok(server)
    }
    fn start(data: &Path, s: &Settings) -> Result<Self, String> {
        let password = settings::secret(data, s.password_ref.as_deref())?
            .unwrap_or(SecretValue::new(settings::random()?));
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| "client HTTP OpenCode indisponible")?;
        if !s.server_url.is_empty() {
            let server = Self {
                data: data.into(),
                ledger: None,
                owned_pid: None,
                base: s.server_url.clone(),
                password: settings::secret(data, s.password_ref.as_deref())?
                    .unwrap_or(SecretValue::new(String::new())),
                client,
                child: Mutex::new(None),
            };
            server.verify()?;
            return Ok(server);
        }
        if let Some((record, path)) = super::ledger::read(data, s)? {
            let saved = settings::secret(data, Some(&record.password_ref))?
                .ok_or("mot de passe du serveur OpenCode absent")?;
            let mut adopted = Self {
                data: data.into(),
                ledger: None,
                owned_pid: None,
                base: record.base,
                password: saved,
                client: client.clone(),
                child: Mutex::new(None),
            };
            if adopted
                .call(reqwest::Method::GET, "/api/info", None)
                .is_ok_and(|info| info["pid"].as_u64() == Some(record.pid as u64))
            {
                adopted.verify()?;
                adopted.owned_pid = Some(record.pid);
                adopted.ledger = Some((path, record.password_ref));
                return Ok(adopted);
            }
            super::ledger::clear(data, &path, &record.password_ref)?;
        }
        let socket = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let port = socket.local_addr().map_err(|e| e.to_string())?.port();
        drop(socket);
        let binary = if s.binary_path == "opencode" {
            escape_engine_acp::program_on_path("opencode")
        } else {
            s.binary_path.clone().into()
        };
        let mut command = Command::new(binary);
        command
            .args(["serve", "--hostname=127.0.0.1", &format!("--port={port}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Native mode intentionally uses the user's ordinary OpenCode home and authentication.
        for (name, value) in settings::secrets(data, s)? {
            command.env(name, value.expose());
        }
        command
            .env_remove("OPENCODE_SERVER_PASSWORD")
            .env("OPENCODE_PASSWORD", password.expose());
        if !s
            .environment
            .iter()
            .any(|v| v.name == "OPENCODE_CONFIG_CONTENT")
            && std::env::var_os("OPENCODE_CONFIG_CONTENT").is_none()
        {
            command.env("OPENCODE_CONFIG_CONTENT", "{}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let child = command
            .spawn()
            .map_err(|e| format!("OpenCode n’a pas démarré : {e}"))?;
        let pid = child.id();
        let mut server = Self {
            data: data.into(),
            ledger: None,
            owned_pid: Some(pid),
            base: format!("http://127.0.0.1:{port}"),
            password,
            client,
            child: Mutex::new(Some(child)),
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if server.verify().is_ok() {
                server.ledger = Some(super::ledger::write(data, s, &server, pid)?);
                return Ok(server);
            }
            if !server.running() {
                return Err("le programme OpenCode s’est arrêté pendant son démarrage".into());
            }
            if Instant::now() >= deadline {
                return Err("OpenCode n’a pas répondu dans le délai de démarrage".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    pub fn running(&self) -> bool {
        let Ok(mut child) = self.child.lock() else {
            return false;
        };
        child
            .as_mut()
            .is_none_or(|child| matches!(child.try_wait(), Ok(None)))
    }
    fn verify(&self) -> Result<(), String> {
        let info = self.call(reqwest::Method::GET, "/api/info", None)?;
        let version = info["version"]
            .as_str()
            .ok_or("serveur sans version OpenCode")?;
        if !version.starts_with("2.") {
            return Err(format!("OpenCode 2 attendu, version reçue : {version}"));
        }
        Ok(())
    }
    pub fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let mut request = self
            .client
            .request(method.clone(), format!("{}{path}", self.base))
            .basic_auth("opencode", Some(self.password.expose()));
        if let Some(body) = body {
            request = request
                .header("Content-Type", "application/json")
                .body(serde_json::to_vec(&body).map_err(|_| "requête OpenCode JSON invalide")?)
        }
        let response = request
            .send()
            .map_err(|_| "serveur OpenCode injoignable ou délai dépassé")?;
        let status = response.status();
        if !status.is_success() {
            return Err(if status == reqwest::StatusCode::UNAUTHORIZED {
                "mot de passe serveur OpenCode refusé".into()
            } else {
                format!(
                    "OpenCode {method} {} : HTTP {}",
                    path.split('?').next().unwrap_or(path),
                    status.as_u16()
                )
            });
        }
        let mut bytes = Vec::new();
        response
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "réponse OpenCode interrompue")?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err("réponse OpenCode trop volumineuse".into());
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|_| "réponse JSON OpenCode illisible".into())
    }
    pub fn location(path: &str, cwd: &Path) -> String {
        let query = reqwest::Url::parse_with_params(
            "http://localhost/",
            [("location[directory]", cwd.to_string_lossy())],
        )
        .expect("fixed URL");
        format!("{path}?{}", query.query().unwrap_or_default())
    }
}
#[cfg(test)]
impl Server {
    /// A server that never answers: nothing listens on the discard port.
    pub(crate) fn unreachable(data: &Path) -> Arc<Self> {
        Arc::new(Self {
            data: data.into(),
            ledger: None,
            owned_pid: None,
            base: "http://127.0.0.1:9".into(),
            password: SecretValue::new(String::new()),
            client: reqwest::blocking::Client::builder()
                .connect_timeout(Duration::from_millis(500))
                .timeout(Duration::from_secs(1))
                .build()
                .unwrap(),
            child: Mutex::new(None),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(pid) = self.owned_pid {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(pid as i32), libc::SIGTERM);
            }
            #[cfg(windows)]
            {
                let _ = Command::new("taskkill.exe")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            if let Ok(mut guard) = self.child.lock() {
                if let Some(mut child) = guard.take() {
                    let end = Instant::now() + Duration::from_secs(1);
                    while matches!(child.try_wait(), Ok(None)) && Instant::now() < end {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    // Signal the group only while its original leader is still ours.
                    if matches!(child.try_wait(), Ok(None)) {
                        #[cfg(unix)]
                        unsafe {
                            libc::kill(-(pid as i32), libc::SIGKILL);
                        }
                        let _ = child.kill();
                    }
                    let _ = child.wait();
                }
            }
            if let Some((path, reference)) = &self.ledger {
                if let Err(error) = super::ledger::clear(&self.data, path, reference) {
                    eprintln!("[escape] registre du serveur OpenCode : {error}");
                }
            }
        }
    }
}
