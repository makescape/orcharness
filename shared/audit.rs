//! The audit log an organization's rules may ask for: who did what and when, never what was said.
//! Compiled into the Kernel and Orcharness Bash, which write it, and into orcli, which checks it
//! without an engine.
//!
//! One file a day (UTC), `YYYY-MM-DD.jsonl`, in a folder of the engine's data that only the user
//! reads. Each line carries the hash of the one before, from one file to the next, so that a line
//! changed or taken out shows; a whole chain computed again shows against an export only.
//!
//! What a line may hold is decided here, by its types: an [`Entry`] takes words, numbers and yes
//! or no. A word has the characters of an identifier or of a host name, anything else is written
//! `other`: no message, argument, path, address or secret has a way in.
use orcharness_rpc::policy::{AuditActor, AuditExportEnd, AuditNote};
use serde_json::Value;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// The folder of an engine's data that holds it.
pub const DIR: &str = "audit";
/// `prev` of the first line of all.
const FIRST: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const HASH: &str = ",\"hash\":\"";
/// Longer than any line: one reads its end alone.
const TAIL: u64 = 64 * 1024;

/// What a line may say beside its fixed fields.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fact {
    Word(String),
    Count(u64),
    Flag(bool),
}

/// One action, before it is numbered and chained.
#[derive(Debug, Clone)]
pub struct Entry {
    actor: AuditActor,
    event: &'static str,
    session: Option<String>,
    turn: Option<u64>,
    project: Option<String>,
    detail: Vec<(&'static str, Fact)>,
}

/// `text` when it can only be a name: letters, digits, `.`, `_`, `:` and `-`, `most` at most.
/// `None` for anything else, a path and an address included.
fn word(text: &str, most: usize) -> Option<String> {
    let name = |c: char| c.is_ascii_alphanumeric() || "._:-".contains(c);
    let fine = (1..=most).contains(&text.len()) && text.chars().all(name);
    fine.then(|| text.to_owned())
}

impl Entry {
    pub fn new(event: &'static str) -> Self {
        Self {
            actor: AuditActor::User,
            event,
            session: None,
            turn: None,
            project: None,
            detail: Vec::new(),
        }
    }

    pub fn by(mut self, actor: AuditActor) -> Self {
        self.actor = actor;
        self
    }

    pub fn session(mut self, id: &str) -> Self {
        self.session = Some(word(id, 200).unwrap_or_else(|| "other".into()));
        self
    }

    pub fn turn(mut self, turn: u64) -> Self {
        self.turn = Some(turn);
        self
    }

    /// The last folder of `path` alone.
    pub fn project(mut self, path: &Path) -> Self {
        self.project = path.file_name().map(|name| {
            let kept = |c: char| c.is_alphanumeric() || " ._-+()".contains(c);
            let name = name.to_string_lossy();
            let name = name.chars().take(100);
            name.map(|c| if kept(c) { c } else { '_' }).collect()
        });
        self
    }

    /// A name: `other` when it has not the characters of one.
    pub fn word(mut self, name: &'static str, value: &str) -> Self {
        let value = word(value, 64).unwrap_or_else(|| "other".into());
        self.detail.push((name, Fact::Word(value)));
        self
    }

    /// The name of a host, longer than another one.
    pub fn host(mut self, value: &str) -> Self {
        let value = word(value, 253).unwrap_or_else(|| "other".into());
        self.detail.push(("host", Fact::Word(value)));
        self
    }

    /// A number of version, without the build after its `+`: `other` when it is none.
    pub fn version(self, value: &str) -> Self {
        let number = value.split('+').next().unwrap_or_default();
        let bare = number.strip_prefix('v').unwrap_or(number);
        let digits = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
        let counted = bare.split(['.', '-']).take(2).filter(|part| digits(part));
        let is_one = counted.count() == 2 && number.len() <= 32;
        self.word("version", if is_one { number } else { "" })
    }

    /// What a client says it is about to do by itself.
    pub fn noted(note: &AuditNote) -> Self {
        let entry = Self::new(note.event.name()).by(note.actor.unwrap_or_default());
        let detail = note.detail.clone().unwrap_or_default();
        let entry = match &detail.version {
            Some(version) => entry.version(version),
            None => entry,
        };
        match detail.lines {
            Some(lines) => entry.count("lines", lines),
            None => entry,
        }
    }

    pub fn count(mut self, name: &'static str, value: u64) -> Self {
        self.detail.push((name, Fact::Count(value)));
        self
    }

    pub fn flag(mut self, name: &'static str, value: bool) -> Self {
        self.detail.push((name, Fact::Flag(value)));
        self
    }

    /// The line `seq`, written field by field: the order of a JSON object depends on how
    /// `serde_json` was built, and the hash covers the exact bytes.
    #[cfg(unix)]
    fn line(&self, seq: u64, now: u64, whose: (&str, &str), policy: &str, prev: &str) -> String {
        let text = |text: &Option<String>| serde_json::json!(text).to_string();
        let turn = self
            .turn
            .map_or_else(|| "null".to_owned(), |turn| turn.to_string());
        let detail: Vec<String> = self
            .detail
            .iter()
            .map(|(name, fact)| match fact {
                Fact::Word(word) => format!("\"{name}\":\"{word}\""),
                Fact::Count(count) => format!("\"{name}\":{count}"),
                Fact::Flag(flag) => format!("\"{name}\":{flag}"),
            })
            .collect();
        let (machine, user) = whose;
        let body = format!(
            "{{\"seq\":{seq},\"tsMs\":{now},\"machine\":\"{machine}\",\"user\":\"{user}\",\
             \"actor\":\"{}\",\"event\":\"{}\",\"session\":{},\"turn\":{turn},\"project\":{},\
             \"detail\":{{{}}},\"policy\":\"{policy}\",\"prev\":\"{prev}\"",
            self.actor.name(),
            self.event,
            text(&self.session),
            text(&self.project),
            detail.join(","),
        );
        let hash = crate::org_policy::sha256(body.as_bytes());
        format!("{body}{HASH}{hash}\"}}")
    }
}

/// A line read back, its own hash right.
struct Line {
    seq: u64,
    prev: String,
    hash: String,
    value: Value,
}

fn parsed(text: &str) -> Result<Line, &'static str> {
    let (body, end) = text.rsplit_once(HASH).ok_or("is no line of this log")?;
    let hash = end.strip_suffix("\"}").ok_or("is no line of this log")?;
    if crate::org_policy::sha256(body.as_bytes()) != hash {
        return Err("was changed: its hash is another one");
    }
    let value: Value = serde_json::from_str(text).map_err(|_| "is no line of this log")?;
    let (seq, prev) = (value["seq"].as_u64(), value["prev"].as_str());
    let (Some(seq), Some(prev)) = (seq, prev) else {
        return Err("is no line of this log");
    };
    Ok(Line {
        seq,
        prev: prev.to_owned(),
        hash: hash.to_owned(),
        value,
    })
}

/// The day `ms` falls in, UTC.
fn day(ms: u64) -> String {
    let days = (ms / 86_400_000) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days.rem_euclid(146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted = (5 * of_year + 2) / 153;
    let date = of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{date:02}")
}

/// The files of the log in `dir`, from the oldest. No folder: none.
fn files(dir: &Path) -> std::io::Result<Vec<String>> {
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let dated = |name: &str| {
        let digits = |at: usize| match at {
            4 | 7 => name.as_bytes()[at] == b'-',
            _ => name.as_bytes()[at].is_ascii_digit(),
        };
        name.len() == 16 && name.ends_with(".jsonl") && (0..10).all(digits)
    };
    let mut names = Vec::new();
    for entry in read {
        if let Some(name) = entry?.file_name().to_str().filter(|name| dated(name)) {
            names.push(name.to_owned());
        }
    }
    names.sort_unstable();
    Ok(names)
}

/// The last whole line of `file`, and how many bytes follow it: a write that never ended.
fn last_line(file: &mut File) -> std::io::Result<(Option<String>, u64)> {
    let size = file.metadata()?.len();
    let from = size.saturating_sub(TAIL);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(TAIL).read_to_end(&mut bytes)?;
    let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') else {
        return match from {
            0 => Ok((None, bytes.len() as u64)),
            _ => Err(std::io::Error::other("a line of it never ends")),
        };
    };
    let start = bytes[..end].iter().rposition(|byte| *byte == b'\n');
    let line = String::from_utf8_lossy(&bytes[start.map_or(0, |at| at + 1)..end]).into_owned();
    Ok((Some(line), (bytes.len() - end - 1) as u64))
}

/// A page of the log: its lines from the oldest, and whether older ones remain.
pub struct Page {
    pub lines: Vec<String>,
    pub more: bool,
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub files: usize,
    pub lines: u64,
    /// `seq` of the first and of the last line. Zero without any.
    pub first: u64,
    pub last: u64,
    pub head: String,
    /// The lines that are the export's, byte for byte.
    pub exported: Option<u64>,
}

/// The lines of an export and its end, checked by themselves.
fn exported(text: &str) -> Result<Vec<(Line, &str)>, String> {
    let broken = |why: &str| format!("the export itself {why}");
    let mut texts: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
    let end = texts.pop().ok_or_else(|| broken("is empty"))?;
    let end: AuditExportEnd = serde_json::from_str(end)
        .map_err(|_| broken("does not end with its count of lines and its last hash"))?;
    let mut lines: Vec<(Line, &str)> = Vec::with_capacity(texts.len());
    for text in texts {
        let line = parsed(text).map_err(|why| broken(&format!("has a line that {why}")))?;
        let last = lines.last();
        if last.is_some_and(|(last, _)| line.seq != last.seq + 1 || line.prev != last.hash) {
            return Err(broken(&format!("misses a line before {}", line.seq)));
        }
        lines.push((line, text));
    }
    let (first, last) = (lines.first(), lines.last());
    let told = (
        end.export,
        end.lines,
        end.first_seq,
        end.last_seq,
        &*end.head,
    );
    let (Some((first, _)), Some((last, _))) = (first, last) else {
        return Err(broken("holds no line"));
    };
    let held = (1, lines.len() as u64, first.seq, last.seq, &*last.hash);
    match told == held {
        true => Ok(lines),
        false => Err(broken("does not hold what its last line says")),
    }
}

/// The last line of an export of `lines`, those of [`Page::lines`] from the oldest.
pub fn export_end(lines: &[String]) -> Option<String> {
    let first = parsed(lines.first()?).ok()?;
    let last = parsed(lines.last()?).ok()?;
    let end = AuditExportEnd {
        export: 1,
        lines: lines.len() as u64,
        first_seq: first.seq,
        last_seq: last.seq,
        head: last.hash,
    };
    serde_json::to_string(&end).ok()
}

/// Checks the log in `dir` by itself, then against `export`. An error names the file at fault.
/// Without an export only an accident or a careless hand shows: a chain can be computed again.
pub fn verify(dir: &Path, export: Option<&str>) -> Result<Verified, String> {
    let export = export.map(exported).transpose()?;
    let mut expected = export.as_ref().map(|lines| lines.iter().peekable());
    #[cfg(unix)]
    let _reading = Lock::shared(dir)?;
    let names = files(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let mut found = Verified {
        files: names.len(),
        lines: 0,
        first: 0,
        last: 0,
        head: FIRST.into(),
        exported: None,
    };
    let (mut start, mut purged, mut same) = (None, Vec::new(), 0);
    for name in &names {
        let text = std::fs::read(dir.join(name)).map_err(|error| format!("{name}: {error}"))?;
        // What follows the last end of line is still being written, or was cut: no line yet.
        let whole = text
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |at| at + 1);
        for (at, text) in String::from_utf8_lossy(&text[..whole]).lines().enumerate() {
            let line = parsed(text).map_err(|why| format!("{name}: line {} {why}", at + 1))?;
            if found.lines == 0 {
                found.first = line.seq;
                start = Some((name.clone(), line.seq, line.prev.clone()));
            } else if line.seq != found.last + 1 || line.prev != found.head {
                return Err(format!(
                    "{name}: line {} is number {} after number {}: lines were taken out or added",
                    at + 1,
                    line.seq,
                    found.last
                ));
            }
            if line.value["event"] == "purge" {
                purged.extend(line.value["detail"]["hash"].as_str().map(str::to_owned));
            }
            if let Some(expected) = &mut expected {
                // Those the log no longer keeps: past its days, as a purge below must say.
                while found.lines == 0 && expected.next_if(|(old, _)| old.seq < line.seq).is_some()
                {
                }
                if let Some((_, exported)) = expected.next_if(|(old, _)| old.seq == line.seq) {
                    if *exported != text {
                        return Err(format!(
                            "{name}: number {} is not the line that was exported",
                            line.seq
                        ));
                    }
                    same += 1;
                }
            }
            found.lines += 1;
            found.last = line.seq;
            found.head = line.hash;
        }
    }
    if let Some((name, seq, prev)) = start {
        let whole = seq == 1 && prev == FIRST;
        if !whole && !purged.contains(&prev) {
            return Err(format!(
                "{name}: the log starts at number {seq}, and no purge says why"
            ));
        }
        let before = |(old, _): &&(Line, &str)| old.seq + 1 == seq;
        let mut exported = export.iter().flatten().filter(before);
        if exported.any(|(old, _)| old.hash != prev) {
            return Err(format!(
                "{name}: number {seq} does not follow what was exported"
            ));
        }
    }
    if let Some((missing, _)) = expected.as_mut().and_then(Iterator::next) {
        let name = names.last().map_or("the log is empty", String::as_str);
        return Err(format!(
            "{name}: the log ends at number {}, and number {} was exported",
            found.last, missing.seq
        ));
    }
    found.exported = export.map(|_| same);
    Ok(found)
}

#[cfg(unix)]
pub use writer::{Audit, Lock};

#[cfg(unix)]
mod writer {
    use super::*;
    use crate::org_policy::Refusal;
    use orcharness_rpc::policy::{AuditState, AuditStatus};
    use std::ffi::CStr;
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::path::PathBuf;
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    /// Past it no turn starts, whatever the days that remain.
    const LIMIT: u64 = 1024 * 1024 * 1024;
    /// The longest wait for another process of the same engine.
    const PATIENCE: Duration = Duration::from_secs(5);
    /// How far back a start looks for a turn that never ended.
    const LOOK_BACK: u64 = 4 * 1024 * 1024;
    /// More than a line and the number of the next one.
    const PROBE: u64 = 4096;

    /// One writer at a time in the folder, as many readers as there are between two writes.
    pub struct Lock(#[allow(dead_code)] File);

    impl Lock {
        fn take(dir: &Path, how: libc::c_int) -> std::io::Result<Self> {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(dir.join(".lock"))?;
            let until = Instant::now() + PATIENCE;
            // SAFETY: flock takes a descriptor this file owns.
            while unsafe { libc::flock(file.as_raw_fd(), how | libc::LOCK_NB) } != 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::WouldBlock || Instant::now() > until {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(Self(file))
        }

        /// For a reader. A folder that is not there has nothing to protect.
        pub fn shared(dir: &Path) -> Result<Option<Self>, String> {
            if !dir.is_dir() {
                return Ok(None);
            }
            match Self::take(dir, libc::LOCK_SH) {
                Ok(lock) => Ok(Some(lock)),
                Err(error) => Err(format!("{}: {error}", dir.display())),
            }
        }
    }

    /// Where the chain stands: held from one write to the next, and read again when another
    /// process wrote.
    struct Tail {
        newest: Option<String>,
        /// Of the newest file.
        len: u64,
        /// Of all the others.
        older: u64,
        seq: u64,
        hash: String,
        machine: String,
    }

    /// The log of one engine's data folder.
    pub struct Audit {
        dir: PathBuf,
        policy: String,
        user: String,
        days: u32,
        limit: u64,
        clock: fn() -> u64,
        tail: Mutex<Option<Tail>>,
        /// Why the last write failed.
        failed: Mutex<Option<String>>,
    }

    impl std::fmt::Debug for Audit {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Audit").field("dir", &self.dir).finish()
        }
    }

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |now| now.as_millis() as u64)
    }

    /// The system account this process runs as, never what a variable says.
    fn account() -> String {
        // SAFETY: a call without argument that cannot fail.
        let id = unsafe { libc::geteuid() };
        let mut buffer = vec![0; 16 * 1024];
        // SAFETY: plain data the call fills, with pointers into `buffer` it is given the size of.
        let name = unsafe {
            let mut entry: libc::passwd = std::mem::zeroed();
            let mut found = std::ptr::null_mut();
            let done = libc::getpwuid_r(
                id,
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            );
            (done == 0 && !found.is_null())
                .then(|| CStr::from_ptr(entry.pw_name).to_string_lossy().into_owned())
        };
        name.and_then(|name| word(&name, 64))
            .unwrap_or_else(|| format!("uid:{id}"))
    }

    fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(test)]
    thread_local! {
        /// The bytes of the log this thread read for its pages.
        pub(super) static READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// `most` bytes of `file` from `from`, or what there is of them.
    fn piece(mut file: &File, from: u64, most: u64) -> std::io::Result<Vec<u8>> {
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.take(most).read_to_end(&mut bytes)?;
        #[cfg(test)]
        READ.set(READ.get() + bytes.len() as u64);
        Ok(bytes)
    }

    /// The number `line` starts with. The rest of it may be missing.
    fn number(line: &[u8]) -> Option<u64> {
        let digits = line.strip_prefix(b"{\"seq\":")?;
        let end = digits.iter().position(|byte| *byte == b',')?;
        std::str::from_utf8(&digits[..end]).ok()?.parse().ok()
    }

    /// How much of `file`, which holds `size` bytes, to read for the lines before number `before`:
    /// what follows is newer. Close to it only: some of what precedes may be newer too.
    fn reach(file: &File, size: u64, before: u64) -> std::io::Result<u64> {
        let (mut from, mut to) = (0, size);
        while to - from > TAIL {
            let middle = from + (to - from) / 2;
            let text = piece(file, middle, PROBE)?;
            let next = text.iter().position(|byte| *byte == b'\n');
            // No line of this log there: the rest is read as it is.
            let Some((next, seq)) = next.and_then(|at| Some((at + 1, number(&text[at + 1..])?)))
            else {
                break;
            };
            let next = middle + next as u64;
            match seq < before {
                true => from = next,
                false => to = next,
            }
        }
        Ok(to)
    }

    /// Gives `each` the whole lines of the first `size` bytes of `file`, from the last one and a
    /// block at a time, until it answers `false`.
    fn backward(
        file: &File,
        size: u64,
        mut each: impl FnMut(&[u8]) -> bool,
    ) -> std::io::Result<()> {
        // `cut`: the end of a line whose start is not read yet. What follows the last end of line
        // is still being written, or was cut: no line yet.
        let (mut at, mut cut, mut whole) = (size, Vec::new(), false);
        while at > 0 {
            let from = at.saturating_sub(TAIL);
            let mut text = piece(file, from, at - from)?;
            text.append(&mut cut);
            while let Some(end) = text.iter().rposition(|byte| *byte == b'\n') {
                if whole && !each(&text[end + 1..]) {
                    return Ok(());
                }
                whole = true;
                text.truncate(end);
            }
            if text.len() as u64 > TAIL {
                return Err(std::io::Error::other("a line of it never ends"));
            }
            (at, cut) = (from, text);
        }
        if whole {
            each(&cut);
        }
        Ok(())
    }

    impl Audit {
        /// The log in `dir`, under the rules of digest `policy`, kept `days`. Nothing is read nor
        /// written yet: a folder that cannot hold it refuses the first action, not the engine.
        pub fn new(dir: PathBuf, policy: &str, days: u32) -> Self {
            Self {
                dir,
                policy: policy.to_owned(),
                user: account(),
                days,
                limit: LIMIT,
                clock: now,
                tail: Mutex::default(),
                failed: Mutex::default(),
            }
        }

        /// Another limit and another clock.
        #[cfg(test)]
        pub fn with(mut self, limit: u64, clock: fn() -> u64) -> Self {
            self.limit = limit;
            self.clock = clock;
            self
        }

        /// Writes `entry`, on the disk when this returns. An error means the action it tells must
        /// not happen: nothing of it is in the log.
        pub fn write(&self, entry: Entry) -> Result<(), Refusal> {
            let written = self.append(&[entry]);
            let mut failed = held(&self.failed);
            match written {
                Ok(()) => {
                    *failed = None;
                    Ok(())
                }
                Err(error) => {
                    let why = error.to_string();
                    *failed = Some(why.clone());
                    Err(Refusal::audit(&why))
                }
            }
        }

        fn append(&self, entries: &[Entry]) -> std::io::Result<()> {
            // Taken out: whatever fails below is read again from the disk.
            let mut tail = held(&self.tail);
            let known = tail.take();
            self.make_dir()?;
            let _writing = Lock::take(&self.dir, libc::LOCK_EX)?;
            let first = known.is_none();
            let mut notes = Vec::new();
            let mut at = self.stands(known, &mut notes)?;
            let now = (self.clock)();
            let today = format!("{}.jsonl", day(now));
            // A clock set back never writes before what is there.
            let name = match &at.newest {
                Some(newest) if *newest > today => newest.clone(),
                _ => today,
            };
            let another = at.newest.as_ref() != Some(&name);
            let expired = match first || another {
                true => self.expired(now, &name, &mut notes)?,
                false => Vec::new(),
            };
            if another {
                at.older += at.len;
                (at.newest, at.len) = (Some(name.clone()), 0);
            }
            let kept = (at.older + at.len).saturating_sub(expired.iter().map(|(_, len)| len).sum());
            let lines = |at: &mut Tail, entries: &[Entry]| {
                let mut text = String::new();
                for entry in entries {
                    let whose = (&*at.machine, &*self.user);
                    let line = entry.line(at.seq + 1, now, whose, &self.policy, &at.hash);
                    let end = line.rfind(HASH).expect("a line has its hash") + HASH.len();
                    at.seq += 1;
                    at.hash = line[end..end + 64].to_owned();
                    text.push_str(&line);
                    text.push('\n');
                }
                text
            };
            // What the log says of itself is written past its limit too: a purge makes room.
            let told = lines(&mut at, &notes);
            let new = lines(&mut at, entries);
            let full = kept + (told.len() + new.len()) as u64 > self.limit;
            let text = match full {
                true => told,
                false => told + &new,
            };
            if !text.is_empty() {
                self.put(&name, at.len, text.as_bytes())?;
                at.len += text.len() as u64;
            }
            for (name, len) in expired {
                std::fs::remove_file(self.dir.join(&name))?;
                at.older -= len;
            }
            if full {
                return Err(std::io::Error::other(format!(
                    "it reached its limit of {} MiB",
                    self.limit / (1024 * 1024)
                )));
            }
            *tail = Some(at);
            Ok(())
        }

        fn make_dir(&self) -> std::io::Result<()> {
            match std::fs::DirBuilder::new().mode(0o700).create(&self.dir) {
                Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                    return Err(error);
                }
                _ => {}
            }
            let info = std::fs::symlink_metadata(&self.dir)?;
            // SAFETY: a call without argument that cannot fail.
            let own = info.is_dir() && info.uid() == unsafe { libc::geteuid() };
            match own && info.mode() & 0o077 == 0 {
                true => Ok(()),
                false => Err(std::io::Error::other("its folder is not the user's alone")),
            }
        }

        /// Adds `text` at the end of `name`, which held `len` bytes, whole or not at all.
        fn put(&self, name: &str, len: u64, text: &[u8]) -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(self.dir.join(name))?;
            let written = file.write_all(text).and_then(|()| file.sync_all());
            if let Err(error) = written {
                // Half a line would make the next one unreadable. Left there, it is cut later.
                let _ = file.set_len(len);
                return Err(error);
            }
            match len {
                0 => File::open(&self.dir)?.sync_all(),
                _ => Ok(()),
            }
        }

        /// Where the chain stands, `known` when nobody wrote since. A line cut by a stop is taken
        /// out and told in `notes`.
        fn stands(&self, known: Option<Tail>, notes: &mut Vec<Entry>) -> std::io::Result<Tail> {
            let names = files(&self.dir)?;
            let newest = names.last();
            let len = |name: &String| -> std::io::Result<u64> {
                Ok(std::fs::metadata(self.dir.join(name))?.len())
            };
            let size = newest.map_or(Ok(0), len)?;
            let same = |known: &Tail| known.newest.as_ref() == newest && size == known.len;
            if let Some(known) = known.filter(same) {
                return Ok(known);
            }
            let mut tail = Tail {
                newest: newest.cloned(),
                len: 0,
                older: 0,
                seq: 0,
                hash: FIRST.into(),
                machine: String::new(),
            };
            for name in names.iter().rev().skip(1) {
                tail.older += len(name)?;
            }
            for (at, name) in names.iter().rev().enumerate() {
                let path = self.dir.join(name);
                let mut file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&path)?;
                let (line, cut) = last_line(&mut file)?;
                if at == 0 {
                    tail.len = file.metadata()?.len() - cut;
                    if cut > 0 {
                        file.set_len(tail.len)?;
                        file.sync_all()?;
                        notes.push(
                            Entry::new("recovery")
                                .by(AuditActor::Schedule)
                                .word("reason", "cut_line")
                                .count("bytes", cut),
                        );
                    }
                }
                // Made and never written: the chain goes on from the file before.
                let Some(line) = line else { continue };
                let line = parsed(&line).map_err(|why| {
                    std::io::Error::other(format!("the last line of {name} {why}"))
                })?;
                (tail.seq, tail.hash) = (line.seq, line.hash);
                tail.machine = line.value["machine"].as_str().unwrap_or_default().into();
                break;
            }
            if word(&tail.machine, 64).is_none() {
                let mut random = [0; 16];
                File::open("/dev/urandom")?.read_exact(&mut random)?;
                tail.machine = random.iter().map(|byte| format!("{byte:02x}")).collect();
            }
            Ok(tail)
        }

        /// The files past their days, but `current`, and in `notes` what makes their absence
        /// lawful: the hash the first line that stays follows.
        fn expired(
            &self,
            now: u64,
            current: &str,
            notes: &mut Vec<Entry>,
        ) -> std::io::Result<Vec<(String, u64)>> {
            let oldest = day(now.saturating_sub(u64::from(self.days) * 86_400_000));
            let mut expired = Vec::new();
            let mut head = None;
            for name in files(&self.dir)? {
                if &name[..10] >= oldest.as_str() || name == current {
                    break;
                }
                let mut file = File::open(self.dir.join(&name))?;
                if let (Some(line), _) = last_line(&mut file)? {
                    let line = parsed(&line).map_err(|why| {
                        std::io::Error::other(format!("the last line of {name} {why}"))
                    })?;
                    head = Some(line.hash);
                }
                expired.push((name, file.metadata()?.len()));
            }
            if let (Some((last, _)), Some(head)) = (expired.last(), head) {
                notes.push(
                    Entry::new("purge")
                        .by(AuditActor::Schedule)
                        .count("files", expired.len() as u64)
                        .word("until", &last[..10])
                        .word("hash", &head),
                );
            }
            Ok(expired)
        }

        /// The turns the last lines tell the start of and not the end: those a stop cut, once no
        /// engine runs them. The day a turn started may be over: the files before the newest are
        /// read too, for as long as [`LOOK_BACK`] is not spent.
        pub fn unfinished(&self) -> std::io::Result<Vec<(String, u64)>> {
            let _reading = Lock::shared(&self.dir).map_err(std::io::Error::other)?;
            let (mut left, mut ends) = (LOOK_BACK, Vec::new());
            for name in files(&self.dir)?.iter().rev() {
                let file = File::open(self.dir.join(name))?;
                let from = file.metadata()?.len().saturating_sub(left);
                let end = piece(&file, from, left)?;
                left -= end.len() as u64;
                ends.push(end);
                if left == 0 {
                    break;
                }
            }
            ends.reverse();
            let mut open: Vec<(String, u64)> = Vec::new();
            for line in String::from_utf8_lossy(&ends.join(&b'\n')).lines() {
                let Ok(line) = parsed(line) else { continue };
                let turn = (line.value["session"].as_str(), line.value["turn"].as_u64());
                let (Some(session), Some(turn)) = turn else {
                    continue;
                };
                let turn = (session.to_owned(), turn);
                match line.value["event"].as_str() {
                    Some("turn.started") => open.push(turn),
                    Some("turn.finished" | "recovery") => open.retain(|one| *one != turn),
                    _ => {}
                }
            }
            Ok(open)
        }

        /// The `limit` lines before number `before`, or the last ones. What is newer is found
        /// without being read, and what is older is not read.
        pub fn page(&self, before: Option<u64>, limit: usize) -> std::io::Result<Page> {
            let _reading = Lock::shared(&self.dir).map_err(std::io::Error::other)?;
            let newer = |line: &[u8]| {
                let seq = number(line);
                before.is_some_and(|before| seq.is_some_and(|seq| seq >= before))
            };
            let (mut lines, mut more) = (Vec::new(), false);
            for name in files(&self.dir)?.iter().rev() {
                let file = File::open(self.dir.join(name))?;
                let mut size = file.metadata()?.len();
                if let Some(before) = before {
                    if newer(&piece(&file, 0, 64)?) {
                        continue;
                    }
                    size = reach(&file, size, before)?;
                }
                backward(&file, size, |line| {
                    if !newer(line) {
                        more = lines.len() == limit;
                        if !more {
                            lines.push(String::from_utf8_lossy(line).into_owned());
                        }
                    }
                    !more
                })?;
                if more {
                    break;
                }
            }
            lines.reverse();
            Ok(Page { lines, more })
        }

        /// Where it stands, for `harness_policy`.
        pub fn status(&self) -> AuditStatus {
            let size = files(&self.dir).and_then(|names| {
                let mut size = 0;
                for name in names {
                    size += std::fs::metadata(self.dir.join(name))?.len();
                }
                Ok(size)
            });
            let reason = held(&self.failed).clone();
            let (bytes, reason) = match size {
                Ok(bytes) => (bytes, reason),
                Err(error) => (0, reason.or(Some(error.to_string()))),
            };
            AuditStatus {
                state: match reason.is_some() {
                    true => AuditState::Closed,
                    false if bytes >= self.limit / 5 * 4 => AuditState::NearlyFull,
                    false => AuditState::Open,
                },
                bytes,
                limit_bytes: self.limit,
                reason,
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::writer::READ;
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    const DAY: u64 = 86_400_000;
    /// 30/12/2026, 08:00 UTC.
    const TODAY: u64 = 1_798_617_600_000;

    fn log(dir: &Path) -> Audit {
        Audit::new(dir.join(DIR), &"a".repeat(64), 365)
    }

    fn fill(log: &Audit, lines: u64) {
        for turn in 0..lines {
            let entry = Entry::new("turn.started").session("s-1").turn(turn);
            log.write(entry).unwrap();
        }
    }

    fn whole(log: &Audit) -> Vec<String> {
        log.page(None, usize::MAX).unwrap().lines
    }

    fn export(log: &Audit) -> String {
        let lines = whole(log);
        let end = export_end(&lines).unwrap();
        format!("{}\n{end}\n", lines.join("\n"))
    }

    fn only_file(log: &Path) -> std::path::PathBuf {
        log.join(files(log).unwrap().pop().unwrap())
    }

    /// The same lines with another history: what somebody who reads this file can do.
    fn chained_again(lines: &[String]) -> String {
        let mut prev = FIRST.to_owned();
        let mut all = String::new();
        for (at, line) in lines.iter().enumerate() {
            let body = line.rsplit_once(HASH).unwrap().0;
            let (head, _) = body.rsplit_once(",\"prev\":\"").unwrap();
            let (_, rest) = head.split_once(',').unwrap();
            let body = format!("{{\"seq\":{},{rest},\"prev\":\"{prev}\"", at + 1);
            prev = crate::org_policy::sha256(body.as_bytes());
            all.push_str(&format!("{body}{HASH}{prev}\"}}\n"));
        }
        all
    }

    #[test]
    fn a_day_is_the_calendars() {
        for (ms, expected) in [
            (0, "1970-01-01"),
            (TODAY, "2026-12-30"),
            (TODAY + 2 * DAY, "2027-01-01"),
            (951_782_400_000, "2000-02-29"),
            (951_868_800_000, "2000-03-01"),
            (4_107_542_399_999, "2100-02-28"),
            (4_107_542_400_000, "2100-03-01"),
        ] {
            assert_eq!(day(ms), expected, "{ms}");
        }
    }

    #[test]
    fn a_changed_removed_or_rebuilt_line_is_told_against_an_export() {
        let dir = tempfile::tempdir().unwrap();
        let log = log(dir.path());
        fill(&log, 6);
        let (folder, exported) = (dir.path().join(DIR), export(&log));
        fill(&log, 2);
        let file = only_file(&folder);
        let name = file.file_name().unwrap().to_str().unwrap().to_owned();
        let checked = verify(&folder, Some(&exported)).unwrap();
        assert_eq!((checked.lines, checked.exported), (8, Some(6)));
        assert_eq!(
            checked.head,
            parsed(whole(&log).last().unwrap()).unwrap().hash
        );

        let kept = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<String> = kept.lines().map(str::to_owned).collect();
        let mut changed = lines.clone();
        changed[2] = changed[2].replace("\"turn\":2", "\"turn\":9");
        let mut removed = lines.clone();
        removed.remove(2);
        let short = lines[..4].join("\n") + "\n";
        for (what, text, alone) in [
            ("changed", changed.join("\n") + "\n", false),
            ("removed", removed.join("\n") + "\n", false),
            // Only the export tells these.
            ("changed, then chained again", chained_again(&changed), true),
            ("removed, then chained again", chained_again(&removed), true),
            ("its end removed", short, true),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(verify(&folder, None).is_ok(), alone, "{what}");
            let error = verify(&folder, Some(&exported)).unwrap_err();
            assert!(error.contains(&name), "{what}: {error}");
        }
        std::fs::remove_file(&file).unwrap();
        assert!(verify(&folder, Some(&exported)).is_err());
        std::fs::write(&file, &kept).unwrap();
        assert!(verify(&folder, Some(&exported)).is_ok());
        // An export that was touched proves nothing either.
        let error = verify(&folder, Some(&exported.replace("\"turn\":1", "\"turn\":7")));
        assert!(error.unwrap_err().contains("the export itself"));
        let cut: Vec<&str> = exported.lines().skip(1).collect();
        let error = verify(&folder, Some(&cut.join("\n"))).unwrap_err();
        assert!(error.contains("the export itself"), "{error}");
    }

    #[test]
    fn a_cut_last_line_is_dropped_and_noted() {
        let dir = tempfile::tempdir().unwrap();
        fill(&log(dir.path()), 3);
        let folder = dir.path().join(DIR);
        let file = only_file(&folder);
        let kept = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("{kept}{{\"seq\":4,\"tsMs\":1")).unwrap();
        // A reader does not mind, and leaves it to the writer.
        assert_eq!(verify(&folder, None).unwrap().lines, 3);
        let log = log(dir.path());
        fill(&log, 1);
        let lines = whole(&log);
        assert_eq!(lines.len(), 5);
        let note = parsed(&lines[3]).unwrap().value;
        assert_eq!(note["event"], "recovery");
        assert_eq!(
            note["detail"],
            serde_json::json!({"reason": "cut_line", "bytes": 17})
        );
        assert_eq!(verify(&folder, None).unwrap().lines, 5);
        // A last line that is whole and wrong was not cut by a stop: nothing is added to it.
        let kept = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, kept.replace("\"turn\":0", "\"turn\":5")).unwrap();
        let fresh = self::log(dir.path());
        let refusal = fresh.write(Entry::new("rules")).unwrap_err().to_string();
        assert!(refusal.starts_with("policy:audit: "), "{refusal}");
    }

    #[test]
    fn a_turn_that_never_ended_is_found_again() {
        let dir = tempfile::tempdir().unwrap();
        let log = log(dir.path());
        assert!(log.unfinished().unwrap().is_empty());
        fill(&log, 3);
        let ended = |event, turn| log.write(Entry::new(event).session("s-1").turn(turn));
        ended("turn.finished", 0).unwrap();
        ended("recovery", 2).unwrap();
        assert_eq!(log.unfinished().unwrap(), [("s-1".to_owned(), 1)]);
    }

    /// Each start writes its `rules` first, in the file of its own day.
    #[test]
    fn a_turn_cut_on_an_earlier_day_is_found_again() {
        let dir = tempfile::tempdir().unwrap();
        let on = |clock| log(dir.path()).with(u64::MAX, clock);
        let write = |log: &Audit, event, turn| {
            let entry = Entry::new(event).session("s-1").turn(turn);
            log.write(entry).unwrap();
        };
        let first = on(|| TODAY - 2 * DAY);
        for turn in 1..=3 {
            write(&first, "turn.started", turn);
        }
        write(&first, "turn.finished", 1);
        // Ended past midnight.
        let second = on(|| TODAY - DAY);
        write(&second, "turn.finished", 2);
        let third = on(|| TODAY);
        third.write(Entry::new("rules")).unwrap();
        assert_eq!(files(&dir.path().join(DIR)).unwrap().len(), 3);
        assert_eq!(third.unfinished().unwrap(), [("s-1".to_owned(), 3)]);
        write(&third, "recovery", 3);
        let fourth = on(|| TODAY + DAY);
        fourth.write(Entry::new("rules")).unwrap();
        assert!(fourth.unfinished().unwrap().is_empty());
    }

    /// The lock is between open files: two logs of one folder stand for two processes, which
    /// `bash/tests` plays with real ones.
    #[test]
    fn two_processes_keep_one_chain() {
        let dir = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| fill(&log(dir.path()), 15));
            }
        });
        let checked = verify(&dir.path().join(DIR), None).unwrap();
        assert_eq!((checked.lines, checked.first, checked.last), (60, 1, 60));
    }

    #[test]
    fn a_full_disk_closes_the_action() {
        let dir = tempfile::tempdir().unwrap();
        let log = log(dir.path()).with(4096, now_for_tests);
        let folder = dir.path().join(DIR);
        let entry = || Entry::new("turn.started").session("s-1").turn(1);
        let mut written = 0;
        let refusal = loop {
            match log.write(entry()) {
                Ok(()) => written += 1,
                Err(refusal) => break refusal.to_string(),
            }
        };
        assert!(refusal.starts_with("policy:audit: "), "{refusal}");
        assert_eq!(verify(&folder, None).unwrap().lines, written);
        let status = log.status();
        assert_eq!(status.state, orcharness_rpc::policy::AuditState::Closed);
        assert!(status.reason.unwrap().contains("limit"));
        // A folder nobody writes in, as a disk that refuses: nothing is lost, and it starts again.
        let open = self::log(dir.path());
        // SAFETY: a call without argument that cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            let file = only_file(&folder);
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
            assert!(open.write(entry()).is_err());
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        open.write(entry()).unwrap();
        assert_eq!(verify(&folder, None).unwrap().lines, written + 1);
        // A folder others can read is not the user's alone.
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(open.write(entry()).is_err());
    }

    fn now_for_tests() -> u64 {
        TODAY
    }

    static CLOCK: AtomicU64 = AtomicU64::new(TODAY);

    #[test]
    fn retention_purges_only_past_its_days() {
        let dir = tempfile::tempdir().unwrap();
        let clock: fn() -> u64 = || CLOCK.load(Ordering::SeqCst);
        let folder = dir.path().join(DIR);
        let log = Audit::new(folder.clone(), "p", 30).with(u64::MAX, clock);
        let names = || files(&folder).unwrap();
        for back in [31, 30, 1] {
            CLOCK.store(TODAY - back * DAY, Ordering::SeqCst);
            fill(&log, 2);
        }
        assert_eq!(names().len(), 3);
        let exported = export(&log);
        CLOCK.store(TODAY, Ordering::SeqCst);
        fill(&log, 1);
        assert_eq!(
            names(),
            ["2026-11-30.jsonl", "2026-12-29.jsonl", "2026-12-30.jsonl"]
        );
        let last = whole(&log);
        let purge = parsed(&last[last.len() - 2]).unwrap().value;
        assert_eq!(purge["event"], "purge");
        assert_eq!(purge["detail"]["until"], "2026-11-29");
        // The export still holds what is gone, and the rest is still its own.
        let checked = verify(&folder, Some(&exported)).unwrap();
        assert_eq!((checked.first, checked.exported), (3, Some(4)));
        // Taken out by hand, the next file is missed.
        std::fs::remove_file(folder.join("2026-11-30.jsonl")).unwrap();
        assert!(verify(&folder, None).unwrap_err().contains("2026-12-29"));
        // A clock set back writes after what is there.
        CLOCK.store(TODAY - 5 * DAY, Ordering::SeqCst);
        fill(&log, 1);
        assert_eq!(names().last().unwrap(), "2026-12-30.jsonl");
    }

    #[test]
    fn pages_do_not_overlap_while_writing() {
        let dir = tempfile::tempdir().unwrap();
        let log = log(dir.path());
        fill(&log, 25);
        let seq = |line: &String| parsed(line).unwrap().seq;
        let first = log.page(None, 10).unwrap();
        fill(&log, 3);
        let second = log.page(Some(seq(&first.lines[0])), 10).unwrap();
        let third = log.page(Some(seq(&second.lines[0])), 10).unwrap();
        let all: Vec<u64> = [&third, &second, &first]
            .iter()
            .flat_map(|page| page.lines.iter().map(seq))
            .collect();
        assert_eq!(all, (1..=25).collect::<Vec<u64>>());
        assert_eq!((first.more, second.more, third.more), (true, true, false));
        let none = self::log(&dir.path().join("empty")).page(None, 5).unwrap();
        assert!(none.lines.is_empty());
    }

    /// The files of three days, the second one a busy day, written at once.
    fn days(folder: &Path, count: [usize; 3]) -> Vec<String> {
        let one = whole(&{
            let log = log(folder);
            fill(&log, 1);
            log
        });
        let all = chained_again(&vec![one[0].clone(); count.iter().sum()]);
        let lines: Vec<String> = all.lines().map(str::to_owned).collect();
        std::fs::remove_file(only_file(&folder.join(DIR))).unwrap();
        let mut from = 0;
        for (day, count) in count.into_iter().enumerate() {
            let name = format!("2026-12-{}.jsonl", 28 + day);
            let text = lines[from..from + count].join("\n") + "\n";
            std::fs::write(folder.join(DIR).join(name), text).unwrap();
            from += count;
        }
        lines
    }

    #[test]
    fn a_page_reads_its_own_lines_and_little_more() {
        let dir = tempfile::tempdir().unwrap();
        let lines = days(dir.path(), [900, 9000, 900]);
        let log = log(dir.path());
        let size = log.status().bytes;
        let (mut before, mut read, mut pages) = (None, Vec::new(), 0);
        loop {
            READ.set(0);
            let page = log.page(before, 500).unwrap();
            // Its lines, and a few blocks: never a file.
            let own: usize = page.lines.iter().map(|line| line.len() + 1).sum();
            let most = own as u64 + 4 * TAIL;
            assert!((own as u64..most).contains(&READ.get()), "{}", READ.get());
            assert!(most < size / 5, "{most} of {size}");
            pages += 1;
            before = Some(parsed(&page.lines[0]).unwrap().seq);
            read.splice(..0, page.lines);
            if !page.more {
                break;
            }
        }
        assert_eq!(pages, 22);
        assert_eq!(read, lines);
    }

    /// Wherever the number falls: on a file's first or last line, on a block's edge, past the end.
    #[test]
    fn a_page_is_the_lines_before_its_number() {
        let dir = tempfile::tempdir().unwrap();
        let lines = days(dir.path(), [300, 700, 200]);
        let log = log(dir.path());
        let folder = dir.path().join(DIR);
        // A write that never ended, and a day made and never written.
        let newest = only_file(&folder);
        let kept = std::fs::read_to_string(&newest).unwrap();
        std::fs::write(&newest, kept + "{\"seq\":1201,\"tsMs\":1").unwrap();
        std::fs::write(folder.join("2026-12-31.jsonl"), "").unwrap();
        for limit in [1, 7, 500] {
            for before in (0..=1203).map(Some).chain([None]) {
                let end = before.map_or(1200, |before: u64| before.saturating_sub(1).min(1200));
                let from = (end as usize).saturating_sub(limit);
                let page = log.page(before, limit).unwrap();
                assert_eq!(page.lines, lines[from..end as usize], "{before:?}, {limit}");
                assert_eq!(page.more, from > 0, "{before:?}, {limit}");
            }
        }
        // What is no line of this log is not taken into memory whole.
        std::fs::write(&newest, "x".repeat(1024 * 1024)).unwrap();
        assert!(log.page(None, 1).is_err());
    }

    /// A client chooses among names, and what it says of them is a version and a number.
    #[test]
    fn a_note_of_a_client_holds_no_text() {
        use orcharness_rpc::policy::{AuditNoteDetail, AuditNoteEvent};
        let dir = tempfile::tempdir().unwrap();
        let log = log(dir.path());
        for event in AuditNoteEvent::ALL {
            for (version, kept) in [
                ("0.1.6", "0.1.6"),
                ("v0.1.6-rc.1+abc", "v0.1.6-rc.1"),
                ("a message of the user", "other"),
                ("marker-text", "other"),
                ("1.marker-text", "other"),
                ("1.2 marker text", "other"),
                ("1.2-0123456789012345678901234567890", "other"),
                ("", "other"),
            ] {
                let detail = AuditNoteDetail {
                    version: Some(version.to_owned()),
                    lines: Some(7),
                };
                let note = AuditNote {
                    event,
                    detail: Some(detail),
                    actor: Some(AuditActor::Mcp),
                };
                log.write(Entry::noted(&note)).unwrap();
                let last = log.page(None, 1).unwrap().lines.remove(0);
                let line: Value = serde_json::from_str(&last).unwrap();
                assert_eq!(line["event"], event.name());
                assert_eq!(line["actor"], "mcp");
                let expected = serde_json::json!({"version": kept, "lines": 7});
                assert_eq!(line["detail"], expected, "{version}");
            }
        }
        assert!(verify(&dir.path().join(DIR), None).is_ok());
    }

    /// Whatever is given where a name is expected, no text gets in.
    #[test]
    fn only_names_get_into_a_line() {
        let dir = tempfile::tempdir().unwrap();
        let log = log(dir.path());
        let long = "x".repeat(300);
        let texts = [
            "say hello to nobody",
            "someone@example.com",
            "/Users/someone/secret",
            "a\"b",
            "two\nlines",
            "",
            &long,
        ];
        for text in texts {
            let entry = Entry::new("exit")
                .word("tool", text)
                .host(text)
                .session(text);
            log.write(entry).unwrap();
        }
        let project = Path::new("/Users/someone/work/me@example.com \"x\"");
        log.write(Entry::new("turn.started").project(project))
            .unwrap();
        let lines = whole(&log);
        for line in &lines[..texts.len()] {
            let value = parsed(line).unwrap().value;
            assert_eq!(
                value["detail"],
                serde_json::json!({"tool": "other", "host": "other"})
            );
            assert_eq!(value["session"], "other");
        }
        let value = parsed(lines.last().unwrap()).unwrap().value;
        assert_eq!(value["project"], "me_example.com _x_");
        let _: orcharness_rpc::policy::AuditLine = serde_json::from_value(value).unwrap();
        assert!(!lines.join("").contains("someone"));
    }

    /// What one write costs: `cargo test --release -p orcharness-kernel-core --lib -- --ignored
    /// --nocapture audit::tests::a_thousand`.
    #[test]
    #[ignore = "a measure"]
    fn a_thousand_writes_are_measured() {
        let dir = tempfile::tempdir().unwrap();
        let log = log(dir.path());
        let mut times: Vec<std::time::Duration> = (0..1000)
            .map(|turn| {
                let entry = Entry::new("exit").session("desk-0123456789").turn(turn);
                let entry = entry.word("kind", "host").host("registry.npmjs.org");
                let started = std::time::Instant::now();
                log.write(entry).unwrap();
                started.elapsed()
            })
            .collect();
        times.sort_unstable();
        let size = log.status().bytes;
        println!(
            "median {:?}, 99th {:?}, worst {:?}, {} bytes a line",
            times[500],
            times[990],
            times[999],
            size / 1000
        );
    }
}
