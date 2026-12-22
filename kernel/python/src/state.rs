//! The task kernel's variables kept across a restart of the harness (gap 14,
//! `docs/agents/kernel-python.md`, "Variables kept across a restart").
//!
//! The kernel pickles its namespace into a file of its own scratch directory, the
//! only place it writes; the harness checks the hash the kernel announced and keeps
//! the bytes in `<data>/kernel-state/<task>/snapshot`, out of every sandboxed
//! process's writable roots: one file, a JSON header line then the payload, replaced
//! by a rename. The header binds the payload's hash to the task, the interpreter and
//! the mode. The harness never unpickles: only a new kernel of the same task, in its
//! sandbox, loads it, after checking the hash again on the bytes it loads.

use crate::{Breach, Event, Kernel, KernelConfig};
use orcharness_kernel_frames::{FromKernel, SkipReason, StateSkip, ToKernel};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

/// Bytes a snapshot file holds at most, enforced at every write as the kernel
/// pickles straight to it; a value that does not fit is skipped.
pub const STATE_LIMIT: u64 = 64 * 1024 * 1024;
/// Name of the host-owned snapshot directory.
pub const STATE_DIR: &str = "kernel-state";
/// Maximum total bytes reserved to persistent snapshots and their staging files.
pub const STATE_STORAGE_LIMIT: u64 = 1024 * 1024 * 1024;
// A record holds at least a kind byte, a u16 name length, a nonempty
// name and a u64 value length. A bitmap of every possible record fits
// in 683 KiB, even for an older snapshot with more than 500 names.
const RECORD_LIMIT: usize = STATE_LIMIT as usize / 12;
const BITMAP_LIMIT: usize = RECORD_LIMIT.div_ceil(8);
const HEADER_LIMIT: u64 = 256 * 1024;
const FORMAT: u32 = 1;
const SNAPSHOT: &str = "snapshot";
const PART: &str = "snapshot.part";
const STORAGE_LOCK: &str = ".storage.lock";
/// Exchange files in the kernel's scratch directory, opened without following a link.
const SAVE_EXCHANGE: &str = ".orcharness-snapshot";
const RESTORE_EXCHANGE: &str = ".orcharness-restore";
/// Names a sentence lists; the rest are counted.
const LISTED: usize = 30;
const NAME_CHARS: usize = 64;

/// Which kernel a snapshot may come back in: the same task, interpreter, minor
/// version, orcharness environment and mode. A value read in full access never
/// reaches a confined kernel, and code saved by a confined one never runs unconfined.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    task: String,
    python: String,
    version: String,
    env: Option<String>,
    sandboxed: bool,
    read_only: bool,
}

impl Identity {
    fn of(config: &KernelConfig, version: &str) -> Self {
        Self {
            task: config.task_id.clone(),
            python: config.python.to_string_lossy().into_owned(),
            version: version.split('.').take(2).collect::<Vec<_>>().join("."),
            env: config
                .python_env
                .as_ref()
                .map(|env| env.shared.to_string_lossy().into_owned()),
            sandboxed: config.sandboxed,
            read_only: config.read_only,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    format: u32,
    identity: Identity,
    /// The turn at whose end the snapshot was taken.
    turn: u32,
    sha256: String,
    bytes: u64,
    /// Left out when saved: told again when restored.
    skipped: Vec<StateSkip>,
}

/// What a snapshot kept, for the journal (`kernel.snapshot`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Saved {
    /// Turn at the end of which these variables were saved.
    pub turn: u32,
    /// Names of variables retained in the snapshot.
    pub saved: Vec<String>,
    /// Variables excluded from the snapshot with the reason for each.
    pub skipped: Vec<StateSkip>,
    /// Size of the snapshot file in bytes.
    pub bytes: u64,
    /// Time spent saving the snapshot, in milliseconds.
    pub duration_ms: u64,
    /// Nothing new kept: `failed` (the kernel could not write it, or its hash did not
    /// match), `secrets` (it holds a known secret value: the old one is removed too),
    /// `storage_limit` (that write would exceed the shared snapshot limit),
    /// `timed_out` (abandoned past a cell's time, the kernel left alive and the old
    /// snapshot kept), `lost` (the kernel died).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
    /// Old records removed while a new snapshot could not be kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclusions: Option<SnapshotExclusions>,
}

/// Positions in a particular durable snapshot, with no names or Python values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotExclusions {
    // Numeric fields keep journal secret redaction from rewriting the bitmap
    // or digest if their encoded text happens to match a known secret.
    sha256: [u8; 32],
    removed: RemovedRecords,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RemovedRecords {
    Bits(Vec<u8>),
    Positions(Vec<u32>),
}

impl RemovedRecords {
    fn new(bits: &[u8]) -> Self {
        let count = bits
            .iter()
            .map(|bits| bits.count_ones() as usize)
            .sum::<usize>();
        if count <= bits.len() / 2 {
            Self::Positions(
                bits.iter()
                    .enumerate()
                    .filter(|&(_, byte)| *byte != 0)
                    .flat_map(|(offset, byte)| {
                        (0..8)
                            .filter(move |bit| byte & (1 << bit) != 0)
                            .map(move |bit| (offset * 8 + bit) as u32)
                    })
                    .collect(),
            )
        } else {
            Self::Bits(bits.to_vec())
        }
    }

    fn apply(self, target: &mut Vec<u8>) {
        match self {
            Self::Bits(bits) if bits.len() <= BITMAP_LIMIT => {
                target.resize(target.len().max(bits.len()), 0);
                for (target, bits) in target.iter_mut().zip(bits) {
                    *target |= bits;
                }
            }
            Self::Positions(positions) if positions.len() <= BITMAP_LIMIT / 2 => {
                for index in positions {
                    let index = index as usize;
                    if index < RECORD_LIMIT {
                        target.resize(target.len().max(index / 8 + 1), 0);
                        target[index / 8] |= 1 << (index % 8);
                    }
                }
            }
            _ => {}
        }
    }
}

struct PreviousSnapshot {
    sha256: String,
    digest: [u8; 32],
    excluded: Vec<u8>,
    pending: Vec<u8>,
}

impl PreviousSnapshot {
    fn new(sha256: String) -> Option<Self> {
        let digest = decode_hex(&sha256, 32)?.try_into().ok()?;
        Some(Self {
            sha256,
            digest,
            excluded: Vec::new(),
            pending: Vec::new(),
        })
    }

    fn remove(&mut self, hex: &str) {
        let Some(bits) = decode_hex(hex, BITMAP_LIMIT) else {
            return;
        };
        self.excluded.resize(self.excluded.len().max(bits.len()), 0);
        for (index, bits) in bits.into_iter().enumerate() {
            let new = bits & !self.excluded[index];
            if new != 0 {
                self.excluded[index] |= new;
                self.pending.resize(self.pending.len().max(index + 1), 0);
                self.pending[index] |= new;
            }
        }
    }

    fn exclusions(&self) -> Option<SnapshotExclusions> {
        (!self.pending.is_empty()).then(|| SnapshotExclusions {
            sha256: self.digest,
            removed: RemovedRecords::new(&self.pending),
        })
    }
}

fn decode_hex(hex: &str, limit: usize) -> Option<Vec<u8>> {
    let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() || pairs.len() > limit {
        return None;
    }
    pairs
        .iter()
        .map(|[high, low]| {
            let high = char::from(*high).to_digit(16)?;
            let low = char::from(*low).to_digit(16)?;
            Some((high * 16 + low) as u8)
        })
        .collect()
}

/// Why a snapshot did not come back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// Truncated, malformed, or its bytes do not match their hash.
    Damaged,
    /// A filesystem operation failed. Preserve the snapshot for a later opening.
    Unavailable,
    /// The snapshot belongs to a different task.
    OtherTask,
    /// The Python environment changed since the variables were saved.
    PythonChanged,
    /// The kernel permission mode changed since the variables were saved.
    ModeChanged,
    /// Loading it stopped the kernel, or took longer than a cell may.
    KernelLost,
}

/// What a new kernel got back, in `kernel.started` and for the model.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Restored {
    /// The turn at whose end the variables were saved; 0 when unknown.
    pub turn: u32,
    /// Names successfully restored into the new kernel.
    pub restored: Vec<String>,
    /// Left out when saved, or saved but failed to load.
    pub missing: Vec<StateSkip>,
    /// Reason an otherwise available snapshot was refused or failed to load.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<Refusal>,
}

impl Restored {
    fn refused(refusal: Refusal) -> Self {
        Self {
            turn: 0,
            restored: Vec::new(),
            missing: Vec::new(),
            refused: Some(refusal),
        }
    }

    /// One line for the model, in English as everything the engine reads.
    pub fn note(&self) -> String {
        if let Some(refusal) = self.refused {
            let why = match refusal {
                Refusal::Damaged => "the saved file is damaged",
                Refusal::OtherTask => "the saved file belongs to another task",
                Refusal::PythonChanged => "the Python interpreter changed since",
                Refusal::ModeChanged => "the sandbox mode changed since",
                Refusal::KernelLost => "loading them stopped the kernel",
                Refusal::Unavailable => return "The saved Python variables could not be loaded due to a filesystem error. The snapshot is kept for another opening.".into(),
            };
            return format!(
                "The saved Python variables were not restored ({why}): variables from earlier cells are gone."
            );
        }
        let mut note = format!(
            "The Python variables saved at the end of turn {} were restored: {}.",
            self.turn,
            listed(self.restored.iter().map(String::clone))
        );
        if !self.missing.is_empty() {
            let missing = self.missing.iter().map(|skip| {
                let why = match skip.reason {
                    SkipReason::DefinedInCell => "defined in a cell",
                    SkipReason::Unpicklable => "cannot be pickled",
                    SkipReason::TooLarge => "over the size cap",
                    SkipReason::SizeUnknown => "its size cannot be bounded",
                    SkipReason::LoadFailed => "failed to load",
                };
                format!("{} ({why})", skip.name)
            });
            note += &format!(
                " Not restored: {}; run their code again if you need them.",
                listed(missing)
            );
        }
        note
    }
}

fn listed(items: impl Iterator<Item = String>) -> String {
    let items: Vec<String> = items.collect();
    if items.is_empty() {
        return "none".into();
    }
    let mut text = items[..items.len().min(LISTED)].join(", ");
    if items.len() > LISTED {
        text += &format!(" and {} more", items.len() - LISTED);
    }
    text
}

/// A name from the kernel, which runs untrusted code: an identifier, or nothing.
fn valid_name(name: &str) -> bool {
    let name = name.strip_suffix('…').unwrap_or(name);
    !name.is_empty()
        && name.chars().count() <= NAME_CHARS
        && !name.starts_with(|c: char| c.is_numeric())
        && name.chars().all(|c| c == '_' || c.is_alphanumeric())
}

fn valid_names(names: Vec<String>) -> Vec<String> {
    names.into_iter().filter(|n| valid_name(n)).collect()
}

fn valid_skips(skips: Vec<StateSkip>) -> Vec<StateSkip> {
    skips.into_iter().filter(|s| valid_name(&s.name)).collect()
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Opens a file the kernel may have replaced, without following a link nor
/// waiting on a FIFO, and only if it is a regular file (checked on the open file).
fn open_no_follow(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a file"));
    }
    Ok(file)
}

fn read_capped(reader: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "over the limit"));
    }
    Ok(data)
}

fn remove(path: &Path) -> bool {
    std::fs::remove_file(path).is_ok()
}

/// The snapshot of one task kernel, held by its supervisor: never by the
/// configuration that background commands clone, so no other kernel of the task
/// saves or loads it.
pub(crate) struct KernelState {
    dir: PathBuf,
    /// The first kernel of this supervisor loads the snapshot; no later one does.
    pub(crate) restore: bool,
    /// A cell ran since the last snapshot.
    pub(crate) dirty: bool,
    /// A failed filesystem operation left earlier variables recoverable on another opening.
    pub(crate) unavailable: bool,
    previous: Option<PreviousSnapshot>,
    /// Journaled deltas to use once the reopened file's identity is checked.
    pub(crate) recovered_exclusions: Vec<SnapshotExclusions>,
}

impl KernelState {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            restore: true,
            dirty: false,
            unavailable: false,
            previous: None,
            recovered_exclusions: Vec::new(),
        }
    }

    /// Removes the snapshot; true when there was one.
    pub(crate) fn discard(&mut self) -> bool {
        self.restore = false;
        self.unavailable = false;
        self.previous = None;
        self.recovered_exclusions.clear();
        remove(&self.dir.join(PART));
        remove(&self.dir.join(SNAPSHOT))
    }

    pub(crate) fn confirm_exclusions(&mut self) {
        if let Some(previous) = &mut self.previous {
            previous.pending.clear();
        }
    }

    /// Takes a snapshot of `kernel`, alive and between cells. `holds_secret` says
    /// whether the bytes hold a secret value the harness knows. A snapshot that fails
    /// or takes longer than a cell may is abandoned: the kernel is never killed for it.
    pub(crate) fn save(
        &mut self,
        kernel: &mut Kernel,
        config: &KernelConfig,
        turn: u32,
        holds_secret: &dyn Fn(&[u8]) -> bool,
    ) -> Saved {
        let started = Instant::now();
        let exchange = config.scratch_dir.join(SAVE_EXCHANGE);
        kernel.next_exec += 1;
        let id = kernel.next_exec;
        let asked = kernel.send(&ToKernel::Snapshot {
            id,
            path: exchange.to_string_lossy().into_owned(),
            limit: STATE_LIMIT,
            budget_ms: config.exec_timeout.as_millis() as u64,
            previous_sha256: self
                .previous
                .as_ref()
                .map(|previous| previous.sha256.clone()),
        });
        let answer = match asked {
            Ok(()) => {
                kernel.state_answer(id, config.exec_timeout, config.interrupt_grace, |bits| {
                    if let Some(previous) = &mut self.previous {
                        previous.remove(&bits);
                    }
                })
            }
            Err(_) => Answer::Dead,
        };
        let mut saved = Saved {
            turn,
            saved: Vec::new(),
            skipped: Vec::new(),
            bytes: 0,
            duration_ms: 0,
            error: None,
            exclusions: None,
        };
        match answer {
            Answer::Frame(FromKernel::Saved {
                saved: names,
                skipped,
                bytes,
                sha256,
                failed: false,
                ..
            }) => {
                saved.saved = valid_names(names);
                saved.skipped = valid_skips(skipped);
                saved.bytes = bytes;
                let header = Header {
                    format: FORMAT,
                    identity: Identity::of(config, &kernel.python_version),
                    turn,
                    sha256,
                    bytes,
                    skipped: saved.skipped.clone(),
                };
                let kept = if saved.saved.is_empty() && saved.skipped.is_empty() {
                    // Nothing to bring back.
                    self.discard();
                    Ok(())
                } else {
                    self.keep(&exchange, &header, holds_secret)
                };
                match kept {
                    Ok(()) => {
                        self.dirty = false;
                        if !saved.saved.is_empty() || !saved.skipped.is_empty() {
                            self.previous = PreviousSnapshot::new(header.sha256);
                        }
                    }
                    Err(Keep::Secret) => {
                        self.discard();
                        saved.error = Some("secrets");
                    }
                    Err(Keep::Failed) => saved.error = Some("failed"),
                    Err(Keep::StorageLimit) => saved.error = Some("storage_limit"),
                }
            }
            // The same namespace as one that went past its time: not tried again.
            Answer::Frame(FromKernel::Saved { slow: true, .. }) | Answer::TimedOut => {
                saved.error = Some("timed_out")
            }
            Answer::Frame(_) => saved.error = Some("failed"),
            Answer::Dead => {
                // The kernel is gone with its variables: so is their snapshot.
                self.discard();
                saved.error = Some("lost");
            }
        }
        if saved.error.is_some() {
            saved.exclusions = self
                .previous
                .as_ref()
                .and_then(PreviousSnapshot::exclusions);
        }
        remove(&exchange);
        saved.duration_ms = started.elapsed().as_millis() as u64;
        saved
    }

    /// The kernel's file, checked against the hash it announced and for the task's
    /// secret values, written as one file beside the old snapshot, flushed, then
    /// renamed over it; not written again when the old one holds the same bytes.
    fn keep(
        &self,
        exchange: &Path,
        header: &Header,
        holds_secret: &dyn Fn(&[u8]) -> bool,
    ) -> Result<(), Keep> {
        let payload = read_capped(open_no_follow(exchange)?, STATE_LIMIT)?;
        if payload.len() as u64 != header.bytes || sha256_hex(&payload) != header.sha256 {
            return Err(Keep::Failed);
        }
        if holds_secret(&payload) {
            return Err(Keep::Secret);
        }
        // The same bytes and the same names left out: the stored file says it already.
        if self.stored_header().is_some_and(|stored| {
            stored.sha256 == header.sha256 && stored.skipped == header.skipped
        }) {
            return Ok(());
        }
        self.write(header, &payload, STATE_STORAGE_LIMIT)
    }

    /// The stored snapshot's header, if it reads.
    fn stored_header(&self) -> Option<Header> {
        let mut line = Vec::new();
        BufReader::new(File::open(self.dir.join(SNAPSHOT)).ok()?)
            .take(HEADER_LIMIT)
            .read_until(b'\n', &mut line)
            .ok()?;
        serde_json::from_slice(&line).ok()
    }

    fn write(&self, header: &Header, payload: &[u8], limit: u64) -> Result<(), Keep> {
        let root = self
            .dir
            .parent()
            .ok_or_else(|| io::Error::other("snapshot has no storage directory"))?;
        orcharness_kernel_platform::private_dir(root)?;
        let lock = orcharness_kernel_platform::private_file(
            OpenOptions::new().create(true).truncate(false).write(true),
        )
        .open(root.join(STORAGE_LOCK))?;
        lock.lock()?;
        orcharness_kernel_platform::private_dir(&self.dir)?;
        let part = self.dir.join(PART);
        remove(&part);
        let header = serde_json::to_vec(header).map_err(io::Error::from)?;
        let bytes = (header.len() + 1 + payload.len()) as u64;
        if snapshot_bytes(root)?.saturating_add(bytes) > limit {
            return Err(Keep::StorageLimit);
        }
        let mut file = orcharness_kernel_platform::private_file(
            OpenOptions::new().write(true).create_new(true),
        )
        .open(&part)?;
        file.write_all(&header)?;
        file.write_all(b"\n")?;
        file.write_all(payload)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&part, self.dir.join(SNAPSHOT))?;
        #[cfg(unix)]
        let _ = File::open(&self.dir).and_then(|dir| dir.sync_all());
        Ok(())
    }

    /// Loads the snapshot into `kernel`, just started. `None`: there is none. A
    /// Invalid snapshots are removed. A failed filesystem operation preserves the snapshot.
    /// A kernel that died or hung loading it is killed, and the caller starts another.
    pub(crate) fn restore_into(
        &mut self,
        kernel: &mut Kernel,
        config: &KernelConfig,
    ) -> Option<Restored> {
        let file = match File::open(self.dir.join(SNAPSHOT)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => return Some(self.unavailable()),
        };
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        if (&mut reader)
            .take(HEADER_LIMIT)
            .read_until(b'\n', &mut line)
            .is_err()
        {
            return Some(self.unavailable());
        }
        let header = serde_json::from_slice::<Header>(&line)
            .ok()
            .filter(|header| header.format == FORMAT);
        let Some(header) = header else {
            return Some(self.refuse(Refusal::Damaged));
        };
        let current = Identity::of(config, &kernel.python_version);
        if header.identity != current {
            let refusal = if header.identity.task != current.task {
                Refusal::OtherTask
            } else if (header.identity.sandboxed, header.identity.read_only)
                != (current.sandboxed, current.read_only)
            {
                Refusal::ModeChanged
            } else {
                Refusal::PythonChanged
            };
            return Some(self.refuse(refusal));
        }
        let payload = match read_capped(reader, STATE_LIMIT) {
            Ok(payload)
                if payload.len() as u64 == header.bytes
                    && sha256_hex(&payload) == header.sha256 =>
            {
                payload
            }
            Ok(_) => return Some(self.refuse(Refusal::Damaged)),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                return Some(self.refuse(Refusal::Damaged))
            }
            Err(_) => return Some(self.unavailable()),
        };
        let Some(mut previous) = PreviousSnapshot::new(header.sha256.clone()) else {
            return Some(self.refuse(Refusal::Damaged));
        };
        for excluded in self.recovered_exclusions.drain(..) {
            if excluded.sha256 == previous.digest {
                excluded.removed.apply(&mut previous.excluded);
            }
        }
        let exchange = config.scratch_dir.join(RESTORE_EXCHANGE);
        remove(&exchange);
        let written = orcharness_kernel_platform::private_file(
            OpenOptions::new().write(true).create_new(true),
        )
        .open(&exchange)
        .and_then(|mut file| file.write_all(&payload));
        if written.is_err() {
            remove(&exchange);
            return Some(self.unavailable());
        }
        kernel.next_exec += 1;
        let id = kernel.next_exec;
        let asked = kernel.send(&ToKernel::Restore {
            id,
            path: exchange.to_string_lossy().into_owned(),
            sha256: header.sha256.clone(),
            limit: STATE_LIMIT,
            excluded: previous.excluded.clone(),
        });
        // No interrupt: a restore cut halfway would leave half a namespace. It may take
        // as long as a cell; past that, this new kernel is killed.
        let answer = match asked {
            Ok(()) => kernel.state_answer(id, config.exec_timeout, Duration::ZERO, |_| {}),
            Err(_) => Answer::Dead,
        };
        remove(&exchange);
        match answer {
            Answer::Frame(FromKernel::Restored {
                restored,
                failed,
                refused: false,
                ..
            }) => {
                self.previous = Some(previous);
                let mut missing = header.skipped;
                missing.extend(valid_skips(failed));
                Some(Restored {
                    turn: header.turn,
                    restored: valid_names(restored),
                    missing,
                    refused: None,
                })
            }
            Answer::Frame(_) => Some(self.refuse(Refusal::Damaged)),
            Answer::TimedOut | Answer::Dead => {
                kernel.kill();
                Some(self.refuse(Refusal::KernelLost))
            }
        }
    }

    /// Removed, so that the next opening does not meet it again.
    fn refuse(&mut self, refusal: Refusal) -> Restored {
        self.discard();
        Restored::refused(refusal)
    }

    fn unavailable(&mut self) -> Restored {
        self.unavailable = true;
        Restored::refused(Refusal::Unavailable)
    }
}

/// Why a snapshot was not kept.
enum Keep {
    Failed,
    Secret,
    StorageLimit,
}

impl From<io::Error> for Keep {
    fn from(_: io::Error) -> Self {
        Keep::Failed
    }
}

/// Persistent storage usage for the machine's settings. Unknown usage stays null.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateStorage {
    /// Bytes in saved kernels and staging files, or unknown on an I/O failure.
    pub used_bytes: Option<u64>,
    /// Shared ceiling checked before publishing another snapshot.
    pub limit_bytes: u64,
}

impl StateStorage {
    /// Read the storage totals without creating or changing any snapshot.
    pub fn read(data_dir: &Path) -> Self {
        Self {
            used_bytes: snapshot_bytes(&data_dir.join(STATE_DIR)).ok(),
            limit_bytes: STATE_STORAGE_LIMIT,
        }
    }
}

fn snapshot_bytes(root: &Path) -> io::Result<u64> {
    let items = match std::fs::read_dir(root) {
        Ok(items) => items,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut total = 0u64;
    for item in items {
        let item = item?;
        if !item.file_type()?.is_dir() {
            continue;
        }
        for name in [SNAPSHOT, PART] {
            match std::fs::symlink_metadata(item.path().join(name)) {
                Ok(metadata) if metadata.is_file() => total = total.saturating_add(metadata.len()),
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(total)
}

enum Answer {
    Frame(FromKernel),
    /// No answer within the time given, nor `grace` after an interrupt; the kernel
    /// is left as it is.
    TimedOut,
    /// Died, or stopped for a cap.
    Dead,
}

impl Kernel {
    /// The answer `id` to a snapshot or a restore; a dead kernel is killed (reaped).
    fn state_answer(
        &mut self,
        id: u64,
        timeout: Duration,
        grace: Duration,
        removed: impl FnMut(String),
    ) -> Answer {
        let writer = std::sync::Arc::clone(&self.writer);
        let interrupt = || {
            if let Ok(mut writer) = writer.lock() {
                let _ = orcharness_kernel_frames::write_frame(
                    &mut *writer,
                    &ToKernel::Interrupt { id },
                );
            }
        };
        let answer = next_answer(
            |wait| self.events.recv_timeout(wait),
            id,
            timeout,
            grace,
            interrupt,
            |call| {
                self.send(&ToKernel::HostReply {
                    id: call,
                    ok: false,
                    result: None,
                    error: Some(
                        "host calls are unavailable during a Python snapshot or restore".into(),
                    ),
                })
                .is_ok()
            },
            removed,
        );
        if matches!(answer, Answer::Dead) {
            self.kill();
        }
        answer
    }
}

/// Waits on the kernel's events for the answer `id`: past `timeout`, `interrupt` once,
/// then `grace` more.
fn next_answer(
    receive: impl Fn(Duration) -> Result<Event, RecvTimeoutError>,
    id: u64,
    timeout: Duration,
    grace: Duration,
    interrupt: impl Fn(),
    refuse_call: impl Fn(u64) -> bool,
    mut removed: impl FnMut(String),
) -> Answer {
    let mut deadline = Instant::now() + timeout;
    let mut interrupted = false;
    let mut saw_removed = false;
    loop {
        let wait = deadline.saturating_duration_since(Instant::now());
        match receive(wait) {
            Ok(Event::Frame(
                answer @ (FromKernel::Saved { id: got, .. } | FromKernel::Restored { id: got, .. }),
            )) if got == id => return Answer::Frame(answer),
            Ok(Event::Frame(FromKernel::SnapshotRemoved { id: got, bits }))
                if got == id && !saw_removed =>
            {
                saw_removed = true;
                removed(bits);
            }
            Ok(Event::Frame(FromKernel::HostCall { id: call, .. })) => {
                if !refuse_call(call) {
                    return Answer::Dead;
                }
            }
            // A CPU cap flagged for the cell that just ended: not this kernel's end.
            Ok(
                Event::Frame(_)
                | Event::Limit {
                    breach: Breach::Cpu { .. },
                    ..
                },
            ) => {}
            Ok(Event::Limit { .. } | Event::Closed(_)) | Err(RecvTimeoutError::Disconnected) => {
                return Answer::Dead
            }
            Err(RecvTimeoutError::Timeout) if !interrupted && !grace.is_zero() => {
                interrupted = true;
                interrupt();
                deadline = Instant::now() + grace;
            }
            Err(RecvTimeoutError::Timeout) => return Answer::TimedOut,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KernelSupervisor;

    #[test]
    fn concurrent_state_writes_share_one_limit_and_keep_existing_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(STATE_DIR);
        let bytes = b"old variables";
        let header = header(bytes);
        let record_bytes = (serde_json::to_vec(&header).unwrap().len() + 1 + bytes.len()) as u64;
        let retained = KernelState::new(root.join("retained"));
        assert!(retained.write(&header, bytes, 2 * record_bytes).is_ok());
        let expected = std::fs::read(retained.dir.join(SNAPSHOT)).unwrap();
        let counts = std::thread::scope(|scope| {
            let first = KernelState::new(root.join("first"));
            let second = KernelState::new(root.join("second"));
            let header = &header;
            let first = scope.spawn(move || first.write(header, bytes, 2 * record_bytes));
            let second = scope.spawn(move || second.write(header, bytes, 2 * record_bytes));
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert_eq!(counts.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            counts
                .iter()
                .filter(|result| matches!(result, Err(Keep::StorageLimit)))
                .count(),
            1
        );
        assert_eq!(
            StateStorage::read(dir.path()).used_bytes,
            Some(2 * record_bytes)
        );
        assert_eq!(
            std::fs::read(retained.dir.join(SNAPSHOT)).unwrap(),
            expected
        );
    }

    fn header(payload: &[u8]) -> Header {
        Header {
            format: FORMAT,
            identity: Identity {
                task: "t".into(),
                python: "/usr/bin/python3".into(),
                version: "3.12".into(),
                env: None,
                sandboxed: true,
                read_only: false,
            },
            turn: 1,
            sha256: sha256_hex(payload),
            bytes: payload.len() as u64,
            skipped: Vec::new(),
        }
    }

    fn snapshot(dir: &Path) -> Vec<u8> {
        std::fs::read(dir.join(SNAPSHOT)).unwrap_or_default()
    }

    /// The harness keeps only what hashes to what the kernel announced, never a value
    /// it knows as a secret (and drops the old snapshot then), and writes nothing
    /// when the snapshot it has holds the same bytes.
    #[test]
    fn the_harness_keeps_only_checked_bytes_without_secrets_and_once() {
        let dir = tempfile::tempdir().unwrap();
        let state = KernelState::new(dir.path().join("state"));
        let exchange = dir.path().join("exchange");
        let none = |_: &[u8]| false;
        std::fs::write(&exchange, b"values").unwrap();

        // Announced for other bytes: nothing written.
        let mut wrong = header(b"values");
        wrong.sha256 = sha256_hex(b"other");
        assert!(matches!(
            state.keep(&exchange, &wrong, &none),
            Err(Keep::Failed)
        ));
        assert!(snapshot(&state.dir).is_empty());

        assert!(state.keep(&exchange, &header(b"values"), &none).is_ok());
        let kept = snapshot(&state.dir);
        assert!(kept.ends_with(b"\nvalues"));

        // A known secret in the bytes: refused.
        let secret = |bytes: &[u8]| bytes.windows(6).any(|w| w == b"values");
        assert!(matches!(
            state.keep(&exchange, &header(b"values"), &secret),
            Err(Keep::Secret)
        ));

        // Same hash as the stored header: the stored file is not written again.
        let mut stored = header(b"values");
        stored.turn = 7;
        let mut file = serde_json::to_vec(&stored).unwrap();
        file.extend_from_slice(b"\nvalues");
        std::fs::write(state.dir.join(SNAPSHOT), &file).unwrap();
        assert!(state.keep(&exchange, &header(b"values"), &none).is_ok());
        assert_eq!(snapshot(&state.dir), file);
        // The same bytes, other names left out: the header is written again.
        let mut other = header(b"values");
        other.skipped = vec![StateSkip {
            name: "big".into(),
            reason: SkipReason::TooLarge,
        }];
        assert!(state.keep(&exchange, &other, &none).is_ok());
        assert_eq!(state.stored_header().unwrap().skipped, other.skipped);
    }

    /// While the harness waits on a snapshot, a CPU cap flagged for the cell that just
    /// ended is not the kernel's end; a memory cap, which stopped it, is.
    #[test]
    fn a_cpu_flag_of_the_last_cell_does_not_end_the_snapshot() {
        let saved = |id| {
            Event::Frame(FromKernel::Saved {
                id,
                saved: Vec::new(),
                skipped: Vec::new(),
                bytes: 0,
                sha256: String::new(),
                failed: false,
                slow: false,
            })
        };
        let (sent, events) = std::sync::mpsc::channel();
        let cpu = Breach::Cpu {
            limit_ms: 1,
            used_ms: 2,
        };
        sent.send(Event::Limit {
            exec_id: 3,
            breach: cpu,
        })
        .unwrap();
        sent.send(saved(6)).unwrap();
        sent.send(saved(7)).unwrap();
        let wait = Duration::from_secs(5);
        assert!(matches!(
            next_answer(
                |wait| events.recv_timeout(wait),
                7,
                wait,
                wait,
                || {},
                |_| true,
                |_| {}
            ),
            Answer::Frame(FromKernel::Saved { id: 7, .. })
        ));
        let memory = Breach::Memory {
            limit_bytes: 1,
            used_bytes: 2,
        };
        sent.send(Event::Limit {
            exec_id: 0,
            breach: memory,
        })
        .unwrap();
        assert!(matches!(
            next_answer(
                |wait| events.recv_timeout(wait),
                8,
                wait,
                wait,
                || {},
                |_| true,
                |_| {}
            ),
            Answer::Dead
        ));
        // No answer: interrupted once, then given up, the kernel left alone.
        let interrupts = std::cell::Cell::new(0);
        let short = Duration::from_millis(20);
        assert!(matches!(
            next_answer(
                |wait| events.recv_timeout(wait),
                9,
                short,
                short,
                || interrupts.set(interrupts.get() + 1),
                |_| true,
                |_| {}
            ),
            Answer::TimedOut
        ));
        assert_eq!(interrupts.get(), 1);
    }

    #[test]
    fn a_host_call_during_a_snapshot_is_rejected_without_holding_up_the_answer() {
        let (sender, events) = std::sync::mpsc::channel();
        sender
            .send(Event::Frame(FromKernel::HostCall {
                id: 2,
                exec_id: 1,
                method: "env.info".into(),
                params: serde_json::Value::Null,
            }))
            .unwrap();
        sender.send(Event::Closed(None)).unwrap();
        let refused = std::cell::Cell::new(None);
        assert!(matches!(
            next_answer(
                |wait| events.recv_timeout(wait),
                1,
                Duration::ZERO,
                Duration::ZERO,
                || {},
                |call| {
                    refused.set(Some(call));
                    true
                },
                |_| {},
            ),
            Answer::Dead
        ));
        assert_eq!(refused.get(), Some(2));
    }

    /// A FIFO planted where the kernel's file should be neither blocks the harness
    /// nor is read: the open does not wait for a writer, and only a regular file passes.
    #[cfg(unix)]
    #[test]
    fn a_fifo_in_place_of_the_kernel_s_file_is_refused_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo");
        let name = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: a valid C string, a plain syscall.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sent.send(open_no_follow(&fifo).is_err());
        });
        assert_eq!(
            received.recv_timeout(Duration::from_secs(5)),
            Ok(true),
            "the open waited on the FIFO, or read it"
        );
        let link = dir.path().join("link");
        std::fs::write(dir.path().join("target"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("target"), &link).unwrap();
        assert!(open_no_follow(&link).is_err());
    }

    /// The snapshot belongs to the supervisor it was given to: a kernel built from
    /// the same configuration (a background command's, a sub-agent's) keeps none.
    #[test]
    fn only_the_task_kernel_keeps_its_variables() {
        let dir = tempfile::tempdir().unwrap();
        let config = KernelConfig {
            python: PathBuf::from("/usr/bin/python3"),
            python_env: None,
            task_id: "t".into(),
            worktree: dir.path().to_path_buf(),
            runtime_dir: dir.path().join("runtime"),
            scratch_dir: dir.path().join("home"),
            denied_roots: Vec::new(),
            extra_directories: Vec::new(),
            readable_roots: Vec::new(),
            home: None,
            write_denied: Vec::new(),
            git_protected: false,
            windows_guard: false,
            linux_absent_guard: None,
            tool_dirs: Vec::new(),
            sandboxed: true,
            read_only: false,
            confined_in_container: false,
            exec_timeout: Duration::from_secs(1),
            interrupt_grace: Duration::from_secs(1),
            startup_timeout: Duration::from_secs(1),
            limits: Default::default(),
            helpers: Vec::new(),
            retained_outputs: None,
            network: None,
            package_cache: None,
            login_path: true,
            git_identity: None,
            audit: None,
        };
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join(SNAPSHOT), b"kept").unwrap();
        let mut task = KernelSupervisor::new(config.clone());
        task.keep_state(state.clone());
        let mut job = KernelSupervisor::new(task.config.clone());
        assert!(job.save_state(1, &|_| false).is_none());
        assert!(!job.discard_state());
        assert!(state.join(SNAPSHOT).exists());
        assert_eq!(task.discard_state(), !cfg!(windows));
    }
}
