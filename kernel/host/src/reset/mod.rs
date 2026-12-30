//! Durable factory reset. The desktop must resume before opening the host, then
//! explicitly finish only after clearing its own SQLite and WebView storage.
mod effects;
mod fs;
pub(crate) mod gate;
mod manifest;
pub(crate) mod ownership;
#[cfg(all(test, not(windows), not(feature = "server")))]
mod tests;

use crate::HarnessHost;
use effects::{Effects, System};
pub use gate::UpdateReservation;
use manifest::{Manifest, PHASES};
pub use orcharness_rpc::reset::{FactoryReset, ResetReport};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STOP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a new reset waits for the lock, so a fork in flight does not read as a reset.
const FORK_GRACE: Duration = Duration::from_millis(500);

impl HarnessHost {
    /// Refuse new machine admissions until a desktop update completes or is abandoned.
    pub fn reserve_update(&self) -> Result<UpdateReservation, String> {
        self.ready_ref()?.reset.reserve_update()
    }
}

fn supported() -> Result<(), String> {
    if cfg!(windows) {
        return Err("the reset of this PC is not available on Windows".into());
    }
    if orcharness_kernel_sandbox::HOST_BUILD {
        return Err("reset refused on a remote host: use the app of this PC".into());
    }
    Ok(())
}

/// A stable sibling lock serializes reset, startup recovery and acknowledgement,
/// including while the data directory itself is missing. It contains no user data.
fn lock(data: &Path, wait: Duration) -> Result<std::fs::File, String> {
    let path = fs::sibling(data, ".reset.lock");
    if fs::exists(&path)?
        && std::fs::symlink_metadata(&path)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
    {
        return Err("reset lock replaced by a link: refused".into());
    }
    let file = orcharness_kernel_platform::private_file(
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true),
    )
    .open(path)
    .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                // A child forked by another thread briefly inherits descriptors
                // until exec. Startup/acknowledgement can wait; a new reset cannot.
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(format!("a reset is already running: {error}")),
        }
    }
    Ok(file)
}

/// Held while the host is open. A data directory whose parent cannot be written still
/// opens, as before resets existed: it gets no lock (`None`), and a reset of it is then
/// refused ([`gate::MachineGate::attached`]). Only a reset in progress refuses an opening.
///
/// Not on Windows, where a reset is never available ([`supported`]): no lock to serialize
/// against, and none written beside the data directory. Its default, `C:\orcharness`, has
/// the drive root as parent, where a standard user may not create a file.
pub(crate) fn opening(data: &Path) -> Result<Option<std::fs::File>, String> {
    fs::protect(data)?;
    if cfg!(windows) {
        return Ok(None);
    }
    let opened = orcharness_kernel_platform::private_file(
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true),
    )
    .open(fs::sibling(data, ".reset.lock"));
    let file = match opened {
        Ok(file) => file,
        Err(error) => {
            eprintln!("[orcharness] reset lock not created, reset unavailable: {error}");
            return Ok(None);
        }
    };
    file.try_lock_shared()
        .map_err(|_| "reset running: opening the harness refused".to_owned())?;
    Ok(Some(file))
}

/// The host lock files beside `data` (`<data>.reset-host-<pid>.lock`, `gate::Machine::attach`)
/// other than this process's own, with their pid.
fn other_host_locks(data: &Path) -> Result<Vec<(String, std::fs::DirEntry)>, String> {
    let prefix = format!(
        "{}.reset-host-",
        data.file_name().ok_or("invalid folder")?.to_string_lossy()
    );
    let own = std::process::id().to_string();
    let mut locks = Vec::new();
    for entry in std::fs::read_dir(data.parent().ok_or("folder without a parent")?)
        .map_err(|e| e.to_string())?
    {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix))
            .and_then(|rest| rest.strip_suffix(".lock"))
        else {
            continue;
        };
        if pid == own || pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        locks.push((pid.to_owned(), entry));
    }
    Ok(locks)
}

fn refuse_other_processes(data: &Path) -> Result<(), String> {
    let mut others = Vec::new();
    for (pid, entry) in other_host_locks(data)? {
        if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
            return Err("invalid host lock: reset refused".into());
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(entry.path())
            .map_err(|e| e.to_string())?;
        if file.try_lock().is_err() {
            others.push(format!("{pid}.lock"));
        }
    }
    if !others.is_empty() {
        others.sort();
        return Err(format!("reset refused: {} other orcharness process(es) use this folder ({}); close them, then try again", others.len(), others.join(", ")));
    }
    Ok(())
}

/// Removes the host lock files of processes that are gone. Every host start writes its own
/// and nothing removed it when the process ended: 60 had piled up beside orcli's data
/// folder on 09/12/2026. A file goes only when no process holds its lock and its pid names
/// no running process, so a host that created its file and has not locked it yet keeps it.
/// Housekeeping only: a listing or a file that fails is left as it was, never a reason to
/// refuse the start.
#[cfg(unix)]
pub(crate) fn remove_stale_host_locks(data: &Path) {
    let Ok(locks) = other_host_locks(data) else {
        return;
    };
    for (pid, entry) in locks {
        let Ok(pid) = pid.parse::<libc::pid_t>() else {
            continue;
        };
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(file) = std::fs::OpenOptions::new().write(true).open(entry.path()) else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        // SAFETY: signal 0 sends nothing, it only asks whether the process exists.
        let gone = unsafe { libc::kill(pid, 0) } != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if gone {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub(crate) fn canonical_original(data: &Path) -> Result<PathBuf, String> {
    if fs::exists(data)? {
        orcharness_kernel_platform::canonicalize(data).map_err(|e| e.to_string())
    } else {
        fs::original(data)
    }
}

pub(crate) fn pending(data: &Path) -> Result<bool, String> {
    fs::exists(&fs::sibling(data, ".reset.json"))
}

impl HarnessHost {
    pub(crate) fn start_api(
        data: &Path,
        machine: &std::sync::Arc<gate::Machine>,
    ) -> Result<(), String> {
        let data = data.to_owned();
        let (ready, bound) = std::sync::mpsc::channel();
        machine.spawn("orcharness-kernel-api", move |machine| {
            let result = (|| -> Result<(), String> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())?;
                runtime.block_on(async {
                    let server =
                        orcharness_kernel_api::bind(&data, None).map_err(|e| e.to_string())?;
                    let _ = ready.send(Ok(()));
                    server
                        .run(async {
                            while !machine.wait(Duration::ZERO) {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                        })
                        .await
                        .map_err(|e| e.to_string())
                })
            })();
            if let Err(error) = result {
                let _ = ready.send(Err(error));
            }
        })?;
        bound.recv().map_err(|e| e.to_string())?
    }

    /// Runs the requested factory reset after reserving exclusive access to host data.
    pub fn factory_reset(&self, request: FactoryReset) -> Result<ResetReport, String> {
        self.reset_from_client(request, None)
    }

    pub(crate) fn reset_from_client(
        &self,
        request: FactoryReset,
        caller: Option<&gate::Client>,
    ) -> Result<ResetReport, String> {
        self.reset_with_client(request, &System, STOP_TIMEOUT, caller, |_| Ok(()))
            .map(|(report, ())| report)
    }

    /// Reserve machine admission and request cancellation before draining daemon
    /// calls. Return its reservation so the daemon keeps it through reply flush.
    pub(crate) fn reset_from_daemon<T>(
        &self,
        request: FactoryReset,
        caller: &gate::Client,
        drain: impl FnOnce(Instant) -> Result<T, String>,
    ) -> Result<(ResetReport, T), String> {
        self.reset_with_client(request, &System, STOP_TIMEOUT, Some(caller), drain)
    }

    #[cfg(all(test, not(windows), not(feature = "server")))]
    fn reset_with(
        &self,
        request: FactoryReset,
        effects: &impl Effects,
    ) -> Result<ResetReport, String> {
        self.reset_with_timeout(request, effects, STOP_TIMEOUT)
    }

    #[cfg(all(test, not(windows), not(feature = "server")))]
    fn reset_with_timeout(
        &self,
        request: FactoryReset,
        effects: &impl Effects,
        timeout: Duration,
    ) -> Result<ResetReport, String> {
        self.reset_with_client(request, effects, timeout, None, |_| Ok(()))
            .map(|(report, ())| report)
    }

    fn reset_with_client<T>(
        &self,
        request: FactoryReset,
        effects: &impl Effects,
        timeout: Duration,
        caller: Option<&gate::Client>,
        drain: impl FnOnce(Instant) -> Result<T, String>,
    ) -> Result<(ResetReport, T), String> {
        supported()?;
        let ready = self.ready_ref()?;
        // Rules that cannot be read may well ask for the log: nothing is erased on a doubt.
        ready.harness.org_policy().ready()?;
        if ready.harness.audit_imposed() {
            return Err(
                "policy:audit: the organization keeps an audit log of this machine, which a reset \
                 would erase."
                    .into(),
            );
        }
        let asked = fs::original(Path::new(&request.data_dir))?;
        if asked != ready.reset_data_dir {
            return Err("reset refused: this folder is not the one this host opened".into());
        }
        fs::protect(&asked)?;
        if !ready.reset.attached() {
            return Err(
                "reset unavailable: the folder that holds the orcharness data cannot be changed"
                    .into(),
            );
        }
        if fs::exists(&asked)? {
            ownership::verify(&asked)?;
        }
        // A child forked by another thread holds the lock until its exec: a moment, not a
        // reset. A real concurrent reset holds it far longer and is still refused.
        let _lock = lock(&asked, FORK_GRACE)?;
        refuse_other_processes(&asked)?;
        let previous = manifest::read(&asked)?;
        if let Some(mut manifest) = previous
            .as_ref()
            .filter(|manifest| manifest.done("sessions") || ready.reset.is_closed())
            .cloned()
        {
            let _reservation = ready.reset.continue_closed(caller)?;
            let drained = drain(Instant::now() + timeout)?;
            if !self.sessions()?.is_empty() {
                return Err("resume refused: sessions are still open; restart orcharness".into());
            }
            // The previous attempt may have closed some journals before failing
            // to persist the sessions mark. Its final inventory is already durable.
            ready.reset.close_journals()?;
            for phase in ["gate", "sessions"] {
                if !manifest.done(phase) {
                    manifest.mark(phase)?;
                }
            }
            complete(&mut manifest, effects)?;
            return Ok((manifest.report(), drained));
        }
        let mut reservation = ready.reset.reserve_reset(caller)?;
        let deadline = Instant::now() + timeout;
        let mut manifest = match previous {
            Some(manifest) => manifest,
            None => inventory(&asked, ready.harness.journal())?,
        };
        manifest.write()?;
        ready
            .install_cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        for login in ready
            .logins
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
        {
            if let crate::logins::AccountOp::SignIn(login) = login {
                login.cancel();
            }
        }
        let drained = drain(deadline)?;
        ready.reset.drain(deadline)?;
        // Calls that were admitted before reservation may have added credentials.
        // Refresh inventory before recording the first completed phase.
        if !manifest.done("sessions") {
            let fresh = inventory(&asked, ready.harness.journal())?;
            merge_inventory(&mut manifest, fresh);
            manifest.write()?;
        }
        if !manifest.done("gate") {
            manifest.mark("gate")?;
        }
        ready.reset.stop();
        {
            let sessions = self.sessions()?;
            for (id, session) in sessions.iter() {
                ready.reset.deny(id);
                session.stop_turn("reset of this PC");
                session.interrupt();
                session.close();
            }
        }
        let sessions = self.join_reset_sessions(deadline);
        let background = ready.reset.join(deadline);
        let errors: Vec<_> = [sessions.err(), background.err()]
            .into_iter()
            .flatten()
            .collect();
        if !errors.is_empty() {
            return Err(errors.join(" ; "));
        }
        // Nothing can create another task now: include that final durable state.
        let fresh = inventory(&asked, ready.harness.journal())?;
        merge_inventory(&mut manifest, fresh);
        manifest.write()?;
        // Beyond this boundary journals may be closed and external cleanup may
        // already have happened: only reset recovery is safe, never ordinary work.
        reservation.keep_closed();
        ready.reset.close_journals()?;
        if !manifest.done("sessions") {
            manifest.mark("sessions")?;
        }
        complete(&mut manifest, effects)?;
        Ok((manifest.report(), drained))
    }

    fn join_reset_sessions(&self, deadline: Instant) -> Result<(), String> {
        loop {
            let mut sessions = self.sessions()?;
            let mut pending = Vec::new();
            for (id, session) in sessions.iter_mut() {
                self.ready_ref()?.reset.deny(id);
                session.interrupt();
                if !session.join_if_finished()? {
                    pending.push(id.clone());
                }
            }
            if pending.is_empty() {
                sessions.clear();
                return Ok(());
            }
            if Instant::now() >= deadline {
                pending.sort();
                return Err(format!("reset abandoned after 30 s: sessions not stopped: {}; no data moved; try again", pending.join(", ")));
            }
            drop(sessions);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn inventory(
    data: &Path,
    journal: &orcharness_kernel_store::journal::Journal,
) -> Result<Manifest, String> {
    ownership::verify(data)?;
    let mut references = BTreeSet::new();
    let book = crate::providers::store::load(data)?;
    for (id, value) in book.instances {
        let id = crate::providers::InstanceId::parse(&id)?;
        if let Some(vars) = value
            .get("environment")
            .and_then(serde_json::Value::as_array)
        {
            for var in vars {
                if let Some(reference) = var.get("secret").and_then(serde_json::Value::as_str) {
                    crate::providers::vault::check_reference(reference)?;
                    references.insert(reference.to_owned());
                    if let Some(name) = var.get("name").and_then(serde_json::Value::as_str) {
                        references.insert(crate::providers::vault::reference_for(&id, name)?);
                    }
                }
            }
        }
    }
    if fs::exists(&data.join("secret-identities.json"))? {
        let identities = orcharness_kernel_core::harness::SecretIdentities::read(data)?;
        for name in identities.names() {
            references.insert(orcharness_kernel_core::harness::secret_identity_reference(
                name,
            ));
        }
    }
    let mut accounts = BTreeSet::new();
    if fs::exists(&data.join("claude-home"))? {
        accounts.insert("default".into());
    }
    let homes = data.join("claude-accounts");
    let mut leftovers = Vec::new();
    if fs::exists(&homes)? {
        fs::plain_dir(&homes)?;
        for entry in std::fs::read_dir(&homes).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            match orcharness_kernel_engine_claude::accounts::AccountId::parse(&name) {
                Ok(id) if !id.is_cli() && name != "codex-cli" && !id.is_default() => {
                    accounts.insert(name);
                }
                _ => leftovers.push(format!(
                    "Claude Code · unrecognized folder {}: sign-out skipped",
                    entry.path().display()
                )),
            }
        }
    }
    let mut repositories = BTreeSet::new();
    let mut repository_tasks = std::collections::BTreeMap::<PathBuf, BTreeSet<String>>::new();
    let mut known_tasks = BTreeSet::new();
    let mut after = 0;
    loop {
        let events = journal
            .events_after(after, 1000)
            .map_err(|e| e.to_string())?;
        if events.is_empty() {
            break;
        }
        for event in events {
            after = event.seq;
            if event.kind != "task.created"
                || !event.payload["gitDir"].is_null()
                || event.payload["inPlace"].as_bool() == Some(true)
            {
                continue;
            }
            known_tasks.insert(event.task_id.clone());
            if let Some(common) = event.payload["commonDir"].as_str().map(PathBuf::from) {
                if common.is_absolute() && !common.starts_with(data) {
                    orcharness_kernel_git::validate_task_id(&event.task_id)
                        .map_err(|e| e.to_string())?;
                    repository_tasks
                        .entry(common.clone())
                        .or_default()
                        .insert(event.task_id.clone());
                    repositories.insert(common);
                }
            } else {
                leftovers.push(format!(
                    "Git · task {}: origin repository not confirmed, cleanup skipped",
                    event.task_id
                ));
            }
        }
    }
    let worktrees = data.join("worktrees");
    if fs::exists(&worktrees)? {
        if fs::plain_dir(&worktrees).is_err() {
            leftovers.push(
                "Git · worktrees root not confirmed: check the external registrations".into(),
            );
        } else {
            for entry in std::fs::read_dir(&worktrees).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if entry.file_type().map_err(|e| e.to_string())?.is_dir()
                    && !known_tasks.contains(&name)
                {
                    leftovers.push(format!(
                        "Git · worktree {name}: unknown repository, check the external registration"
                    ));
                }
            }
        }
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis();
    let manifest = Manifest {
        version: 1,
        original: data.into(),
        quarantine: fs::sibling(data, &format!(".reset-{stamp}")),
        keychain_references: references.into_iter().collect(),
        keychain_accounts: std::collections::BTreeMap::new(),
        claude_accounts: accounts.into_iter().collect(),
        claude_homes: std::collections::BTreeMap::new(),
        repositories: repositories.into_iter().collect(),
        repository_tasks,
        phases_done: Vec::new(),
        leftovers,
    };
    let mut manifest = manifest;
    manifest.claude_homes = manifest
        .claude_accounts
        .iter()
        .map(|account| {
            let id = orcharness_kernel_engine_claude::accounts::AccountId::parse(account)
                .map_err(|e| e.to_string())?;
            Ok((
                account.clone(),
                orcharness_kernel_engine_claude::accounts::account_dir(data, &id),
            ))
        })
        .collect::<Result<_, String>>()?;
    manifest.keychain_accounts = manifest
        .keychain_references
        .iter()
        .map(|reference| {
            (
                reference.clone(),
                crate::providers::vault::reset_account(data, reference),
            )
        })
        .collect();
    manifest.validate(data)?;
    Ok(manifest)
}

fn complete(manifest: &mut Manifest, effects: &impl Effects) -> Result<(), String> {
    for phase in PHASES.into_iter().skip(2) {
        if !manifest.done(phase) {
            effects::run(manifest, phase, effects)?;
            manifest.mark(phase)?;
        }
    }
    Ok(())
}

fn merge_inventory(manifest: &mut Manifest, fresh: Manifest) {
    fn merge<T: Ord>(to: &mut Vec<T>, from: Vec<T>) {
        to.extend(from);
        to.sort();
        to.dedup();
    }
    merge(&mut manifest.keychain_references, fresh.keychain_references);
    manifest.keychain_accounts.extend(fresh.keychain_accounts);
    merge(&mut manifest.claude_accounts, fresh.claude_accounts);
    manifest.claude_homes.extend(fresh.claude_homes);
    merge(&mut manifest.repositories, fresh.repositories);
    for (repository, tasks) in fresh.repository_tasks {
        manifest
            .repository_tasks
            .entry(repository)
            .or_default()
            .extend(tasks);
    }
    merge(&mut manifest.leftovers, fresh.leftovers);
}

/// Called BEFORE opening a harness at startup. Missing manifest means no pending
/// operation. Unfinished external phases use the original path, even after rename.
pub fn resume(data_dir: &Path) -> Result<ResetReport, String> {
    resume_with(data_dir, &System)
}

fn resume_with(data_dir: &Path, effects: &impl Effects) -> Result<ResetReport, String> {
    supported()?;
    let data = fs::original(data_dir)?;
    let _lock = lock(&data, Duration::from_secs(5))?;
    refuse_other_processes(&data)?;
    let Some(mut manifest) = manifest::read(&data)? else {
        return Ok(ResetReport {
            data_dir: data.display().to_string(),
            ..ResetReport::default()
        });
    };
    if !manifest.done("quarantine") && !fs::exists(&data)? && !fs::exists(&manifest.quarantine)? {
        return Err("resume impossible: data and quarantine not found; no folder deleted".into());
    }
    let machine = gate::machine(&data);
    let mut reservation = machine.reserve()?;
    machine.drain(Instant::now() + STOP_TIMEOUT)?;
    // Startup has no sessions. A live host must use its coordinated RPC instead.
    if machine.has_hosts()
        || !machine
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty()
    {
        return Err("resume refused: a host is still open; use harness_factory_reset".into());
    }
    let deadline = Instant::now() + STOP_TIMEOUT;
    machine.stop();
    machine.join(deadline)?;
    machine.close_journals()?;
    // A crash may precede the inventory refresh of an already admitted mutation.
    // Re-read the durable configuration while the original directory still exists.
    if !manifest.done("sessions") && fs::exists(&data.join("journal.sqlite3"))? {
        let journal = orcharness_kernel_store::journal::Journal::open_query_only(
            data.join("journal.sqlite3"),
        )
        .map_err(|e| e.to_string())?;
        let fresh = inventory(&data, &journal)?;
        journal.close().map_err(|e| e.to_string())?;
        merge_inventory(&mut manifest, fresh);
        manifest.write()?;
    }
    for phase in ["gate", "sessions"] {
        if !manifest.done(phase) {
            manifest.mark(phase)?;
        }
    }
    reservation.keep_closed();
    complete(&mut manifest, effects)?;
    Ok(manifest.report())
}

/// Explicit acknowledgement from the desktop AFTER its own storage was cleared.
/// Never automatically removes a pending or incomplete operation.
pub fn finish(data_dir: &Path) -> Result<(), String> {
    supported()?;
    let data = fs::original(data_dir)?;
    let _lock = lock(&data, Duration::from_secs(5))?;
    if let Some(manifest) = manifest::read(&data)? {
        if !manifest.done("purge") {
            return Err("reset unfinished: call resume before finish".into());
        }
        std::fs::remove_file(fs::sibling(&data, ".reset.json")).map_err(|e| e.to_string())?;
        fs::sync_parent(&data)?;
    }
    Ok(())
}

#[cfg(all(test, any(windows, feature = "server")))]
#[test]
fn unsupported_hosts_refuse_recovery_without_modifying_data() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("state"), "keep").unwrap();
    assert!(resume(&data).is_err());
    assert_eq!(std::fs::read_to_string(data.join("state")).unwrap(), "keep");
    assert!(!pending(&data).unwrap());
}
