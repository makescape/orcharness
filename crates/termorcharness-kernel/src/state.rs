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

use crate::{Event, Kernel, KernelConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};
use termorcharness_protocol::{FromKernel, SkipReason, StateSkip, ToKernel};

/// Bytes of pickled values a snapshot holds at most; what does not fit is skipped.
pub const STATE_LIMIT: u64 = 64 * 1024 * 1024;
/// The outer pickle's own bytes (names, module names) over [`STATE_LIMIT`].
const PAYLOAD_SLACK: u64 = 1024 * 1024;
const HEADER_LIMIT: u64 = 256 * 1024;
const FORMAT: u32 = 1;
const SNAPSHOT: &str = "snapshot";
const PART: &str = "snapshot.part";
/// Exchange files in the kernel's scratch directory, opened without following a link.
const SAVE_EXCHANGE: &str = ".termorcharness-snapshot";
const RESTORE_EXCHANGE: &str = ".termorcharness-restore";
const SAVE_TIMEOUT: Duration = Duration::from_secs(30);
const RESTORE_TIMEOUT: Duration = Duration::from_secs(60);
/// Names a sentence lists; the rest are counted.
const LISTED: usize = 30;
const NAME_CHARS: usize = 64;

/// Which kernel a snapshot may come back in: the same task, interpreter, minor
/// version, termorcharness environment and mode. A value read in full access never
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
    pub turn: u32,
    pub saved: Vec<String>,
    pub skipped: Vec<StateSkip>,
    pub bytes: u64,
    pub duration_ms: u64,
    /// Nothing kept: `failed` (the kernel could not write it, or its hash did not
    /// match), `lost` (the kernel died or ignored the interrupt, and was killed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
}

/// Why a snapshot did not come back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// Unreadable, truncated, or its bytes do not match their hash.
    Damaged,
    OtherTask,
    PythonChanged,
    ModeChanged,
    /// Loading it stopped the kernel, or took too long.
    KernelLost,
}

/// What a new kernel got back, in `kernel.started` and for the model.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Restored {
    /// The turn at whose end the variables were saved; 0 when unknown.
    pub turn: u32,
    pub restored: Vec<String>,
    /// Left out when saved, or saved but failed to load.
    pub missing: Vec<StateSkip>,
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

/// Opens a file the kernel may have replaced, without following a link.
fn open_no_follow(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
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
        return Err(io::Error::other("over the limit"));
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
}

impl KernelState {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            restore: true,
            dirty: false,
        }
    }

    /// Removes the snapshot; true when there was one.
    pub(crate) fn discard(&mut self) -> bool {
        self.restore = false;
        remove(&self.dir.join(PART));
        remove(&self.dir.join(SNAPSHOT))
    }

    /// Takes a snapshot of `kernel`, alive and between cells.
    pub(crate) fn save(&mut self, kernel: &mut Kernel, config: &KernelConfig, turn: u32) -> Saved {
        let started = Instant::now();
        let exchange = config.scratch_dir.join(SAVE_EXCHANGE);
        kernel.next_exec += 1;
        let id = kernel.next_exec;
        let asked = kernel.send(&ToKernel::Snapshot {
            id,
            path: exchange.to_string_lossy().into_owned(),
            limit: STATE_LIMIT,
        });
        let answer = asked
            .ok()
            .and_then(|()| kernel.state_answer(id, SAVE_TIMEOUT, config.interrupt_grace));
        let mut saved = Saved {
            turn,
            saved: Vec::new(),
            skipped: Vec::new(),
            bytes: 0,
            duration_ms: 0,
            error: None,
        };
        match answer {
            Some(FromKernel::Saved {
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
                    self.keep(&exchange, &header)
                };
                if kept.is_err() {
                    saved.error = Some("failed");
                }
                self.dirty = false;
            }
            Some(_) => saved.error = Some("failed"),
            None => {
                // The kernel is gone with its variables: so is their snapshot.
                self.discard();
                saved.error = Some("lost");
            }
        }
        remove(&exchange);
        saved.duration_ms = started.elapsed().as_millis() as u64;
        saved
    }

    /// The kernel's file, checked against the hash it announced, written as one file
    /// beside the old snapshot, flushed, then renamed over it.
    fn keep(&self, exchange: &Path, header: &Header) -> io::Result<()> {
        let payload = read_capped(open_no_follow(exchange)?, STATE_LIMIT + PAYLOAD_SLACK)?;
        if payload.len() as u64 != header.bytes || sha256_hex(&payload) != header.sha256 {
            return Err(io::Error::other("the file does not match its hash"));
        }
        termorcharness_platform::private_dir(&self.dir)?;
        let part = self.dir.join(PART);
        remove(&part);
        let mut file =
            termorcharness_platform::private_file(OpenOptions::new().write(true).create_new(true))
                .open(&part)?;
        serde_json::to_writer(&mut file, header)?;
        file.write_all(b"\n")?;
        file.write_all(&payload)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&part, self.dir.join(SNAPSHOT))?;
        #[cfg(unix)]
        let _ = File::open(&self.dir).and_then(|dir| dir.sync_all());
        Ok(())
    }

    /// Loads the snapshot into `kernel`, just started. `None`: there is none. A
    /// refused or failed one is removed; a kernel that died or hung loading it is
    /// killed, and the caller starts another.
    pub(crate) fn restore_into(
        &mut self,
        kernel: &mut Kernel,
        config: &KernelConfig,
    ) -> Option<Restored> {
        let file = match File::open(self.dir.join(SNAPSHOT)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => return Some(self.refuse(Refusal::Damaged)),
        };
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let header = (&mut reader)
            .take(HEADER_LIMIT)
            .read_until(b'\n', &mut line)
            .ok()
            .and_then(|_| serde_json::from_slice::<Header>(&line).ok())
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
        let payload = match read_capped(reader, STATE_LIMIT + PAYLOAD_SLACK) {
            Ok(payload)
                if payload.len() as u64 == header.bytes
                    && sha256_hex(&payload) == header.sha256 =>
            {
                payload
            }
            _ => return Some(self.refuse(Refusal::Damaged)),
        };
        let exchange = config.scratch_dir.join(RESTORE_EXCHANGE);
        remove(&exchange);
        let written =
            termorcharness_platform::private_file(OpenOptions::new().write(true).create_new(true))
                .open(&exchange)
                .and_then(|mut file| file.write_all(&payload));
        if written.is_err() {
            remove(&exchange);
            return Some(Restored::refused(Refusal::Damaged));
        }
        kernel.next_exec += 1;
        let id = kernel.next_exec;
        let asked = kernel.send(&ToKernel::Restore {
            id,
            path: exchange.to_string_lossy().into_owned(),
            sha256: header.sha256.clone(),
            limit: STATE_LIMIT + PAYLOAD_SLACK,
        });
        // No interrupt: a restore cut halfway would leave half a namespace.
        let answer = asked
            .ok()
            .and_then(|()| kernel.state_answer(id, RESTORE_TIMEOUT, Duration::ZERO));
        remove(&exchange);
        match answer {
            Some(FromKernel::Restored {
                restored,
                failed,
                refused: false,
                ..
            }) => {
                let mut missing = header.skipped;
                missing.extend(valid_skips(failed));
                Some(Restored {
                    turn: header.turn,
                    restored: valid_names(restored),
                    missing,
                    refused: None,
                })
            }
            Some(_) => Some(self.refuse(Refusal::Damaged)),
            None => {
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
}

impl Kernel {
    /// The answer `id` to a snapshot or a restore. `None`: the kernel died, went over
    /// a cap, or still had not answered `grace` after an interrupt, and was killed.
    fn state_answer(&mut self, id: u64, timeout: Duration, grace: Duration) -> Option<FromKernel> {
        let mut deadline = Instant::now() + timeout;
        let mut interrupted = false;
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(wait) {
                Ok(Event::Frame(
                    answer @ (FromKernel::Saved { id: got, .. }
                    | FromKernel::Restored { id: got, .. }),
                )) if got == id => return Some(answer),
                Ok(Event::Frame(_)) => {}
                Ok(Event::Limit { .. } | Event::Closed(_))
                | Err(RecvTimeoutError::Disconnected) => {
                    self.kill();
                    return None;
                }
                Err(RecvTimeoutError::Timeout) if !interrupted && !grace.is_zero() => {
                    interrupted = true;
                    let _ = self.send(&ToKernel::Interrupt { id });
                    deadline = Instant::now() + grace;
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.kill();
                    return None;
                }
            }
        }
    }
}
