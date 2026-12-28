//! The additional folders of a session, with rights folder by folder (`rootAttributionProtocol`):
//! the Kernel's contract (`docs/agents/session-placement.md`), kept by this daemon.
//!
//! Every command reads them and none writes there (`sandbox.rs`). The `put` command of the
//! sandbox (`folders.rs`) asks this daemon for one file; it raises a card that names the folder,
//! and an approval that names it back lets the daemon write, if the file is still the one the
//! card showed. What was written is known to the byte from the session's record
//! (`<session>/roots/record.jsonl`, beside the kept bytes), read by the rules both hosts share
//! (`shared/root_ledger.rs`).

use super::*;
use crate::changes::MAX_LINES;
use crate::folder_watch;
use crate::root_ledger::{self as ledger, Intent, Ledger, Refusal, Refused, RestoreIntent};
use crate::write_preview::{INPUT_LIMIT, OUTPUT_LIMIT, unified};
use orcharness_rpc::changes::FileChange;
use orcharness_rpc::roots::{
    RootChanges, RootObserved, RootRestoreCall, RootRestoreRefusal, RootRestoreResult, RootState,
    SessionRoot, SessionRoots, SessionRootsCall,
};
use orcharness_rpc::session::CardWriteDiffView;
use std::io::Write as _;

/// The id of the project's own folder, in every session.
const PRIMARY: &str = "primary";
/// In the session's folder: the record, and the versions of the files by their digest.
const FOLDER: &str = "roots";
const RECORD: &str = "record.jsonl";
/// Additional folders of one session, as the Kernel's.
const MOST: usize = 16;
/// Files of one folder whose lines are read: a Git process each.
const MAX_FILES: usize = 200;
/// What a card shows of a file's text before its detail is asked for.
const SHOWN: usize = 2000;
/// The user's own programs and settings, which are no working folders.
const SETTINGS: [&str; 5] = [".config", ".local/bin", ".codex", ".claude", ".grok"];
const SYSTEM: [&str; 9] = [
    "/dev", "/etc", "/proc", "/sys", "/usr", "/bin", "/sbin", "/lib", "/lib64",
];
const IN_PLAN: &str = "Plan mode writes nothing: describe the change in the plan";
/// What a session with additional folders cannot be: their rights hold by the sandbox and by
/// cards, which this mode has not.
pub(super) const NO_FULL: &str =
    "a session with additional folders runs in Plan or Auto: YOLO (full) asks for no approval";

/// One host writes at a time: the file a card showed is read again, then replaced, with no other
/// write of this daemon in between.
static WRITES: Mutex<()> = Mutex::new(());

fn refused(reason: impl std::fmt::Display) -> String {
    format!("Additional folders: {reason}")
}

/// An additional folder, as it was when the session started.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Root {
    pub(super) path: PathBuf,
    device: u64,
    inode: u64,
}

impl Root {
    fn capture(path: &str) -> Result<Self, String> {
        if !Path::new(path).is_absolute() {
            return Err(refused(format!("{path} is not an absolute path")));
        }
        let missing = |error| refused(format!("{path}: {error}"));
        let real = fs::canonicalize(path).map_err(missing)?;
        let info = fs::symlink_metadata(&real).map_err(missing)?;
        if !info.is_dir() || real.to_str().is_none() {
            return Err(refused(format!("{path} is not a folder that can be named")));
        }
        let (device, inode) = os::place(&info);
        Ok(Self {
            path: real,
            device,
            inode,
        })
    }

    pub(super) fn record(&self) -> Value {
        json!({"path": self.path, "device": self.device, "inode": self.inode})
    }

    pub(super) fn recorded(record: &Value) -> Vec<Self> {
        let rows = record["roots"].as_array().into_iter().flatten();
        rows.filter_map(|row| {
            Some(Self {
                path: row["path"].as_str()?.into(),
                device: row["device"].as_u64()?,
                inode: row["inode"].as_u64()?,
            })
        })
        .collect()
    }

    fn id(&self) -> String {
        ledger::root_id(&self.path, self.device, self.inode)
    }

    fn state(&self) -> RootState {
        match fs::symlink_metadata(&self.path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => RootState::Missing,
            Ok(info)
                if info.is_dir()
                    && os::place(&info) == (self.device, self.inode)
                    // A folder above it that became a link leads elsewhere.
                    && fs::canonicalize(&self.path).is_ok_and(|real| real == self.path) =>
            {
                RootState::Present
            }
            _ => RootState::Replaced,
        }
    }

    pub(super) fn present(&self) -> bool {
        self.state() == RootState::Present
    }

    fn view(&self) -> SessionRoot {
        SessionRoot {
            root_id: self.id(),
            path: self.path.display().to_string(),
            primary: false,
            state: self.state(),
        }
    }

    /// The folder's own name, for a card.
    fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or(self.path.as_os_str());
        name.to_string_lossy().into_owned()
    }

    fn gone(&self) -> String {
        let path = self.path.display();
        match self.state() {
            RootState::Missing => {
                format!("{path} is gone: nothing can be written there in this session")
            }
            _ => format!(
                "another folder is at {path} since this session started: nothing can be written there"
            ),
        }
    }
}

fn overlaps(path: &Path, other: &Path) -> bool {
    path.starts_with(other) || other.starts_with(path)
}

/// The additional folders a start asks for beside `project`, checked. Never understood halfway:
/// a folder left out without a word would be missing from the session.
pub(super) fn asked(
    params: &Value,
    mode: &str,
    project: Option<&Path>,
    data: &Path,
) -> Result<Vec<Root>, String> {
    let given = &params["extraDirectories"];
    let paths: Vec<String> = match given {
        Value::Null => Vec::new(),
        _ => serde_json::from_value(given.clone())
            .map_err(|_| refused("extraDirectories is a list of paths"))?,
    };
    match (&params["rootAttribution"], paths.is_empty()) {
        (Value::Null, true) => return Ok(Vec::new()),
        (Value::Null, false) => {
            return Err(refused(
                "Orcharness Bash opens them with rights folder by folder only: send rootAttribution 1",
            ));
        }
        (_, true) => return Err("rootAttribution goes with extraDirectories".into()),
        (version, false) if *version == json!(1) => {}
        _ => return Err("this host speaks version 1 of rootAttribution only".into()),
    }
    if mode == "full" {
        return Err(NO_FULL.into());
    }
    if !available() {
        return Err(refused(
            "this machine has no sandbox to keep them read-only",
        ));
    }
    let project = project.ok_or_else(|| refused("they go beside a project"))?;
    if paths.len() > MOST {
        return Err(refused(format!("at most {MOST} in a session")));
    }
    let mut roots: Vec<Root> = Vec::new();
    for path in &paths {
        let root = Root::capture(path)?;
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    check(&roots, project, data)?;
    Ok(roots)
}

pub(super) fn available() -> bool {
    os::preview::SUPPORTED && crate::sandbox::probe(&crate::sandbox::Backend::native()).is_ok()
}

/// Separate working folders of the user's, and nothing else.
fn check(roots: &[Root], project: &Path, data: &Path) -> Result<(), String> {
    let homes: Vec<PathBuf> = std::env::var_os("HOME")
        .map(PathBuf::from)
        .into_iter()
        .chain(os::account_home())
        .filter(|home| home.is_absolute())
        .map(|home| home.canonicalize().unwrap_or(home))
        .collect();
    let private = crate::secret_names::SECRET_STORES.iter().chain(&SETTINGS);
    let mut protected: Vec<PathBuf> = homes
        .iter()
        .flat_map(|home| private.clone().map(|name| home.join(name)))
        .chain(SYSTEM.map(PathBuf::from))
        .chain([data.to_path_buf()])
        .collect();
    let real = |path: &PathBuf| path.canonicalize().ok();
    protected.extend(protected.iter().filter_map(real).collect::<Vec<_>>());
    for (index, root) in roots.iter().enumerate() {
        let path = &root.path;
        let git = |part: std::path::Component| part.as_os_str().eq_ignore_ascii_case(".git");
        if path.components().any(git)
            || overlaps(path, project)
            || roots[..index]
                .iter()
                .any(|earlier| overlaps(path, &earlier.path))
        {
            return Err(refused(
                "select separate working folders, outside Git metadata",
            ));
        }
        // One around a home, or around what the sandbox keeps closed, would open it.
        let around = homes.iter().any(|home| home.starts_with(path))
            || path.parent().is_none()
            || crate::sandbox::closed_roots()
                .iter()
                .any(|root| root.starts_with(path));
        if around || protected.iter().any(|kept| overlaps(path, kept)) {
            return Err(refused(format!(
                "{} holds or overlaps protected data or settings",
                path.display()
            )));
        }
        if path.ancestors().any(|above| above.join(LOCK).is_file()) {
            return Err(refused("a folder outside harness data is expected"));
        }
    }
    Ok(())
}

/// `path` beneath one of `roots`, as the record names it.
fn place<'a>(roots: &'a [Root], path: &str) -> Result<(&'a Root, String), String> {
    let asked = Path::new(path);
    let (root, beneath) = roots
        .iter()
        .find_map(|root| Some((root, asked.strip_prefix(&root.path).ok()?)))
        .ok_or_else(|| {
            let listed: Vec<_> = roots.iter().map(|r| r.path.display().to_string()).collect();
            format!(
                "{path} is in no additional folder of this session ({}). The project is written \
                 by ordinary commands",
                listed.join(", ")
            )
        })?;
    let parts: Option<Vec<&str>> = beneath
        .components()
        .map(|part| match part {
            std::path::Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    let beneath = parts
        .filter(|parts| !parts.is_empty())
        .ok_or("put needs the path of a file beneath the folder, without `..`")?
        .join("/");
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{feff}');
    // A repository's own files, whatever its place beneath the folder.
    if beneath.chars().any(hidden) || beneath.split('/').any(|p| p.eq_ignore_ascii_case(".git")) {
        return Err(format!("forbidden path: {beneath}"));
    }
    // Both versions of a file written there are kept until the session is deleted.
    if crate::secret_names::secret_location(&beneath).is_some() {
        return Err(format!("{beneath} may hold a secret: the user writes it"));
    }
    Ok((root, beneath))
}

/// The session's record of what this daemon wrote in its additional folders.
struct Record {
    folder: PathBuf,
}

/// One event of it.
struct Row {
    seq: i64,
    kind: String,
    turn: usize,
    said: Value,
}

impl Record {
    fn of(session: &Session) -> Self {
        Self {
            folder: session.runs.join(FOLDER),
        }
    }

    /// Oldest first. A row that a crash cut is none: what it was about shows on the disk.
    fn rows(&self) -> Result<Vec<Row>, String> {
        let text = match fs::read(self.folder.join(RECORD)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            read => read.map_err(|error| refused(format!("their record: {error}")))?,
        };
        let rows = text.split(|byte| *byte == b'\n').filter_map(|line| {
            let mut row: Value = serde_json::from_slice(line).ok()?;
            Some(Row {
                seq: row["seq"].as_i64()?,
                kind: row["kind"].as_str()?.to_owned(),
                turn: row["turn"].as_u64()? as usize,
                said: row["payload"].take(),
            })
        });
        Ok(rows.collect())
    }

    fn ledger(rows: &[Row], id: &str) -> Ledger {
        Ledger::read(rows.iter().map(|r| (r.seq, r.kind.as_str(), &r.said)), id)
    }

    /// On the disk before anything goes on.
    fn add(&self, turn: usize, kind: &str, said: Value) -> Result<i64, String> {
        let failed = |error: std::io::Error| refused(format!("their record: {error}"));
        self.open().map_err(failed)?;
        let seq = self.rows()?.last().map_or(1, |row| row.seq + 1);
        let path = self.folder.join(RECORD);
        let new = !path.exists();
        let mut options = OpenOptions::new();
        let options = os::nofollow(options.read(true).append(true).create(true));
        let mut file = os::private(options).open(&path).map_err(failed)?;
        let row = json!({"seq": seq, "kind": kind, "turn": turn, "tsMs": now_millis(),
            "payload": said});
        // After one that a crash cut short, on a line of its own.
        let cut = file.metadata().map_err(failed)?.len() > 0 && {
            let mut last = [0];
            file.seek(std::io::SeekFrom::End(-1))
                .and_then(|_| file.read_exact(&mut last))
                .map_err(failed)?;
            last != *b"\n"
        };
        let line = format!("{}{row}\n", if cut { "\n" } else { "" });
        file.write_all(line.as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| {
                if new {
                    os::sync_dir(&self.folder)
                } else {
                    Ok(())
                }
            })
            .map_err(failed)?;
        Ok(seq)
    }

    fn open(&self) -> std::io::Result<()> {
        match os::private_dir(&mut DirBuilder::new()).create(&self.folder) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => Err(error),
            _ => Ok(()),
        }
    }

    fn kept(&self, name: &str) -> Option<PathBuf> {
        let hex = name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit());
        let path = hex.then(|| self.folder.join(name))?;
        path.is_file().then_some(path)
    }

    fn blob(&self, name: &str) -> Option<Vec<u8>> {
        let bytes = fs::read(self.kept(name)?).ok()?;
        (ledger::digest(&bytes) == name).then_some(bytes)
    }

    fn keep(&self, bytes: &[u8]) -> Result<String, String> {
        let name = ledger::digest(bytes);
        if self.blob(&name).is_some() {
            return Ok(name);
        }
        let kept = (|| {
            self.open()?;
            // One that a stop cut short holds fewer bytes than its name says: replaced whole.
            let mut file = tempfile::NamedTempFile::new_in(&self.folder)?;
            file.write_all(bytes)?;
            file.as_file().sync_all()?;
            file.persist(self.folder.join(&name))?;
            os::sync_dir(&self.folder)
        })();
        kept.map_err(|error| refused(format!("a copy of the file: {error}")))?;
        Ok(name)
    }
}

/// The start of `text`, `most` bytes at most, whole characters.
fn start(text: &str, most: usize) -> &str {
    let mut end = most.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The change a card would make, as its detail shows it.
fn preview(before: Option<&[u8]>, after: &str) -> CardWriteDiffView {
    let before = before.unwrap_or_default();
    if before.len() > INPUT_LIMIT || after.len() > INPUT_LIMIT {
        return CardWriteDiffView::Unavailable { truncated: true };
    }
    let text = std::str::from_utf8(before).ok();
    let Some(before) = text.filter(|text| !text.contains('\0') && !after.contains('\0')) else {
        return CardWriteDiffView::Binary;
    };
    let mut diff = unified(before, after);
    let truncated = diff.len() > OUTPUT_LIMIT;
    if truncated {
        diff.truncate(start(&diff, OUTPUT_LIMIT).len());
    }
    CardWriteDiffView::Text { diff, truncated }
}

/// A write asked for by the sandbox, with the file as its card shows it.
struct Asked {
    root: Root,
    path: String,
    text: String,
    before: Option<Vec<u8>>,
}

impl Asked {
    fn full(&self) -> String {
        self.root.path.join(&self.path).display().to_string()
    }

    fn card(&self, id: &str, task: &str, turn: usize) -> Value {
        let shown = start(&self.text, SHOWN);
        let name = self.root.name();
        json!({
            "id": id, "taskId": task, "turn": turn, "kind": "host_call", "name": "fs.write",
            "summary": format!("Write {} in the folder {name}", self.path),
            "input": {"path": self.path, "text": shown, "rootId": self.root.id(), "allowForTurn": false},
            "groupable": false,
            "root": {"id": self.root.id(), "path": self.root.path, "primary": false},
        })
    }

    fn detail(&self) -> Value {
        let text = start(&self.text, INPUT_LIMIT);
        json!({
            "payload": json!({"path": self.path, "text": text}).to_string(),
            "truncated": text.len() < self.text.len(),
            "writeDiff": preview(self.before.as_deref(), &self.text),
        })
    }

    /// The file is replaced if it is still the one the card showed. The record has the intent
    /// before the file changes.
    fn make(&self, record: &Record, turn: usize) -> Result<(), String> {
        let _writing = WRITES.lock().unwrap_or_else(|lock| lock.into_inner());
        if !self.root.present() {
            return Err(self.root.gone());
        }
        let now = ledger::content(&self.root.path, &self.path)?;
        if now != self.before {
            return Err(format!(
                "{} changed while the approval was open: nothing was written. Read it again",
                self.full()
            ));
        }
        let before = now.as_deref().map(|bytes| record.keep(bytes)).transpose()?;
        let after = record.keep(self.text.as_bytes())?;
        let intent = Intent {
            root_id: self.root.id(),
            path: self.path.clone(),
            before,
            after: after.clone(),
            tool_id: String::new(),
        };
        let seq = record.add(turn, ledger::INTENT, intent.record())?;
        let done = ledger::put(
            &self.root.path,
            &self.path,
            self.text.as_bytes(),
            now.is_some(),
        );
        let mut said = json!({"rootId": intent.root_id, "path": self.path, "intentSeq": seq});
        if let Err(reason) = done {
            said["error"] = json!(reason);
            record.add(turn, ledger::WRITE_FAILED, said)?;
            return Err(format!("writing {}: {reason}", self.full()));
        }
        said["after"] = json!(after);
        record.add(turn, ledger::WROTE, said).map(drop)
    }
}

/// Raises the card made from its id, with its detail. A yes comes back only for a command that
/// still waits, in a turn that still runs.
pub(super) type AskRoot<'a> =
    dyn FnMut(&dyn Fn(&str) -> Value, Value) -> (Decision, Option<String>) + 'a;

impl Daemon {
    /// `op: write` of the sandbox: `put`. One card a file, whatever the user said of another.
    pub(super) fn root_write(
        &self,
        task: &str,
        turn: usize,
        mode: &str,
        asked: &Value,
        ask: &mut AskRoot<'_>,
    ) -> Answer {
        let (Some(path), Some(text)) = (asked["path"].as_str(), asked["text"].as_str()) else {
            return Err("unknown put request".into());
        };
        if mode == "plan" {
            return Err(IN_PLAN.into());
        }
        let (roots, record) = {
            let state = self.state.lock().unwrap();
            let session = &state.sessions[task];
            (session.roots.clone(), Record::of(session))
        };
        let (root, beneath) = place(&roots, path)?;
        if !root.present() {
            return Err(root.gone());
        }
        let write = Asked {
            before: ledger::content(&root.path, &beneath)?,
            root: root.clone(),
            path: beneath,
            text: text.to_owned(),
        };
        if write.before.as_deref() == Some(text.as_bytes()) {
            return Ok(json!({"path": write.full(), "unchanged": true}));
        }
        match ask(&|id| write.card(id, task, turn), write.detail()) {
            (Decision::Allow | Decision::AllowTurn, _) => {}
            (Decision::Deny, Some(note)) => return Err(format!("refused: {note}")),
            (Decision::Deny, None) => return Err("the user refused this write".into()),
            (Decision::Unanswered, _) => return Err(proxy::UNANSWERED.into()),
        }
        write.make(&record, turn)?;
        Ok(json!({"path": write.full(), "bytes": text.len()}))
    }

    /// Runs `call`, a call to `tool` of the MCP server `server`, and keeps what moved meanwhile in
    /// each additional folder: such a server writes there without a card.
    pub(super) fn watched(
        &self,
        task: &str,
        turn: usize,
        (server, tool): (&str, &str),
        call: impl FnOnce() -> Answer,
    ) -> Answer {
        let (roots, record) = {
            let state = self.state.lock().unwrap();
            let session = &state.sessions[task];
            let roots: Vec<Root> = session.open_roots().cloned().collect();
            (roots, Record::of(session))
        };
        let looks = roots.iter().map(|root| folder_watch::look(&root.path));
        let before: Vec<_> = looks.collect();
        let answer = call();
        for (root, before) in roots.iter().zip(&before) {
            let said = folder_watch::observed(&root.id(), &root.path, before, server, tool);
            let _writing = WRITES.lock().unwrap_or_else(|lock| lock.into_inner());
            if let Some(said) = said
                && let Err(error) = record.add(turn, folder_watch::OBSERVED, said)
            {
                eprintln!("{error}");
            }
        }
        answer
    }

    /// `harness_session_roots`.
    pub(super) fn session_roots(&self, params: &Value) -> Answer {
        let call: SessionRootsCall =
            serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
        let state = self.state.lock().unwrap();
        let session = state.sessions.get(&call.task_id);
        let session = session.ok_or("Unknown Bash session")?;
        let roots = (!session.roots.is_empty()).then(|| session.root_views());
        serde_json::to_value(SessionRoots { roots }).map_err(|error| error.to_string())
    }

    /// `harness_root_restore`: everything the task did in one folder goes back, between two
    /// turns, or nothing does. The state stays locked: no turn starts meanwhile.
    pub(super) fn restore_root(&self, params: &Value) -> Answer {
        let call: RootRestoreCall =
            serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
        let key = &call.idempotency_key;
        if key.is_empty() || key.len() > admission::KEY_BYTES {
            return Err("invalid idempotency key: 1 to 256 bytes expected".into());
        }
        let key = ledger::digest(key.as_bytes());
        let state = self.state.lock().unwrap();
        let session = state.sessions.get(&call.task_id);
        let session = session.ok_or("Unknown Bash session")?;
        if session.state == "running" || state.is_making(&call.task_id) {
            return Err("the agent is still working: wait for the end of the turn".into());
        }
        let answer = |result: RootRestoreResult| {
            serde_json::to_value(result).map_err(|error| error.to_string())
        };
        let told = |refused: Refused| {
            answer(RootRestoreResult::Refused {
                code: match refused.code {
                    Refusal::UnknownRoot => RootRestoreRefusal::UnknownRoot,
                    Refusal::Missing => RootRestoreRefusal::Missing,
                    Refusal::Replaced => RootRestoreRefusal::Replaced,
                    Refusal::Changed => RootRestoreRefusal::Changed,
                    Refusal::Drifted => RootRestoreRefusal::Drifted,
                    Refusal::Nothing => RootRestoreRefusal::Nothing,
                    Refusal::Unreadable => RootRestoreRefusal::Unreadable,
                },
                reason: refused.reason,
                paths: refused.paths,
            })
        };
        let Some(root) = session.roots.iter().find(|root| root.id() == call.root_id) else {
            let reason = "this session has no additional folder of that id";
            return told(Refused::new(Refusal::UnknownRoot, reason));
        };
        let _writing = WRITES.lock().unwrap_or_else(|lock| lock.into_inner());
        let record = Record::of(session);
        let ledger = Record::ledger(&record.rows()?, &call.root_id);
        let done = |files: Vec<String>, seq| {
            answer(RootRestoreResult::Restored {
                root_id: call.root_id.clone(),
                files,
                seq,
            })
        };
        if let Some((seq, files)) = ledger.restored(&key) {
            return done(files.to_vec(), seq);
        }
        match root.state() {
            RootState::Present => {}
            RootState::Missing => return told(Refused::new(Refusal::Missing, root.gone())),
            RootState::Replaced => return told(Refused::new(Refusal::Replaced, root.gone())),
        }
        let blob = |name: &str| record.blob(name);
        let restore = match ledger.restore(&root.path, call.expected_seq, &key, blob) {
            Ok(restore) => restore,
            Err(refused) => return told(refused),
        };
        if !restore.going_on {
            let intent = RestoreIntent {
                root_id: call.root_id.clone(),
                key: key.clone(),
                files: restore.steps.clone(),
            };
            record.add(session.turns, ledger::RESTORE_INTENT, intent.record())?;
        }
        restore.write(&root.path)?;
        let files = restore.paths();
        let said = json!({"rootId": call.root_id, "key": key, "files": files});
        let seq = record.add(session.turns, ledger::RESTORED, said)?;
        done(files, seq)
    }
}

impl Session {
    /// The project first, then the additional folders with their state now.
    pub(super) fn root_views(&self) -> Vec<SessionRoot> {
        let primary = SessionRoot {
            root_id: PRIMARY.into(),
            path: self.origin.display().to_string(),
            primary: true,
            state: match self.origin.is_dir() {
                true => RootState::Present,
                false => RootState::Missing,
            },
        };
        let others = self.roots.iter().map(Root::view);
        std::iter::once(primary).chain(others).collect()
    }

    /// What its commands may read: a folder removed or replaced since is left out, the others
    /// go on.
    pub(super) fn open_roots(&self) -> impl Iterator<Item = &Root> {
        self.roots.iter().filter(|root| root.present())
    }

    /// `harness_changes.roots`: what this daemon wrote in each additional folder, never a
    /// comparison of the folder, which its user keeps working in.
    pub(super) fn root_changes(&self) -> Result<Option<Vec<RootChanges>>, String> {
        if self.roots.is_empty() {
            return Ok(None);
        }
        let record = Record::of(self);
        let rows = record.rows()?;
        let mut room = MAX_LINES;
        let each = self.roots.iter().map(|root| {
            let view = root.view();
            let present = view.state == RootState::Present;
            let mut ledger = Record::ledger(&rows, &view.root_id);
            if present {
                ledger.settle(&root.path);
            }
            let (mut files, mut drifted, mut truncated) = (Vec::new(), Vec::new(), false);
            for (path, held) in ledger.changed() {
                let now = ledger::now(&root.path, path);
                if !present || held.mixed || !matches!(now, Ok(Some(now)) if now == held.after) {
                    drifted.push(path.clone());
                }
                if files.len() == MAX_FILES {
                    truncated = true;
                    continue;
                }
                let before = held.before.as_deref().map(|name| record.kept(name));
                let after = record.kept(&held.after);
                let status = if before.is_none() { "A" } else { "M" };
                let mut file = FileChange {
                    path: path.clone(),
                    old_path: None,
                    status: status.into(),
                    add: 0,
                    del: 0,
                    binary: false,
                    lines: Vec::new(),
                };
                match (before, after) {
                    (Some(None), _) | (_, None) => truncated = true,
                    (before, Some(after)) => {
                        let before = before.flatten();
                        let read = crate::changes::pair(
                            before.as_deref(),
                            &after,
                            &mut file,
                            &mut room,
                            &mut truncated,
                        );
                        truncated |= read.is_err();
                    }
                }
                files.push(file);
            }
            RootChanges {
                root: view,
                files,
                drifted,
                truncated,
                seq: ledger.seq,
                restoring: ledger.restoring.is_some(),
                observed: ledger
                    .observed
                    .into_iter()
                    .map(|seen| RootObserved {
                        server: seen.server,
                        tool: seen.tool,
                        files: seen.files,
                        partial: seen.partial,
                    })
                    .collect(),
            }
        });
        Ok(Some(each.collect()))
    }

    /// What the model must know of a folder taken back since its last turn: its memory of those
    /// files is wrong.
    pub(super) fn restored_note(&self) -> Result<Option<String>, String> {
        if self.roots.is_empty() || self.turns == 0 {
            return Ok(None);
        }
        let rows = Record::of(self).rows()?;
        let back = |root: &&Root| {
            let id = root.id();
            rows.iter().any(|row| {
                row.kind == ledger::RESTORED && row.turn == self.turns && row.said["rootId"] == id
            })
        };
        let folders: Vec<&Path> = (self.roots.iter().filter(back))
            .map(|root| root.path.as_path())
            .collect();
        Ok((!folders.is_empty()).then(|| {
            format!(
                "Since your last turn the user took back every change you made in these folders: \
                 {}. Read their files again before you rely on them.",
                json!(folders)
            )
        }))
    }
}
