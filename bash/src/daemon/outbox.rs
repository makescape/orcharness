//! What the daemon says to a client, its answers and the events, in the order it was said. A thread
//! of the client's own writes it. Most of it is said while every session is held: whoever speaks
//! leaves a line here and goes on, so a client that does not read keeps nobody waiting but itself.

use super::*;
use std::collections::VecDeque;
use std::io::BufWriter;

/// The events a client may leave unread, in bytes: past it, the client is left. As many answers may
/// wait for it: past it, the next one waits for room.
const UNREAD: usize = 64 * 1024 * 1024;

/// Where a client's responses and events go.
pub(super) enum Output {
    Socket(UnixStream),
    /// The process's real standard output (`os::take_stdout`).
    Stdio(File),
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self {
            Output::Socket(socket) => socket.write(bytes),
            Output::Stdio(file) => file.write(bytes),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Output::Socket(socket) => socket.flush(),
            Output::Stdio(file) => file.flush(),
        }
    }
}

enum Line {
    Event(Vec<u8>),
    Answer(Vec<u8>),
    /// An answer with files: written as it is encoded, never a second time in memory.
    Files(Box<Response>),
}

/// One client. It is there as long as this is: its thread writes what is left, then ends.
pub(super) struct Writer {
    unread: Arc<Unread>,
    stdio: bool,
}

struct Unread {
    limit: usize,
    lines: Mutex<Lines>,
    changed: Condvar,
}

#[derive(Default)]
struct Lines {
    waiting: VecDeque<Line>,
    /// Bytes of the events, then of the answers, not written yet.
    events: usize,
    answers: usize,
    /// Lines said, and written, since the client came.
    said: u64,
    written: u64,
    /// Nobody speaks to it any more.
    ended: bool,
    /// It does not read, or it is gone: nothing more is said to it.
    left: bool,
}

impl Writer {
    pub(super) fn new(output: Output) -> Self {
        Self::bounded(output, UNREAD)
    }

    fn bounded(output: Output, limit: usize) -> Self {
        let stdio = matches!(output, Output::Stdio(_));
        let unread = Arc::new(Unread {
            limit,
            lines: Mutex::default(),
            changed: Condvar::new(),
        });
        let its = Arc::clone(&unread);
        thread::spawn(move || its.write_to(output));
        Self { unread, stdio }
    }

    /// The process that started this one, on its standard streams.
    pub(super) fn is_stdio(&self) -> bool {
        self.stdio
    }

    /// Says `line` without ever waiting for the client: safe with the sessions held.
    pub(super) fn say(&self, line: Vec<u8>) -> std::io::Result<()> {
        let mut lines = self.unread.lines.lock().unwrap();
        // One alone always goes, whatever its length.
        if lines.events > 0 && lines.events + line.len() > self.unread.limit {
            lines.leave();
            self.unread.changed.notify_all();
        }
        self.add(lines, Line::Event(line)).map(drop)
    }

    /// Answers the client, once it has read enough of the answers before. Not with the sessions
    /// held.
    pub(super) fn answer(&self, response: &Response) -> std::io::Result<()> {
        let line = serde_json::to_vec(response)?;
        let full = |lines: &mut Lines| {
            !lines.left && lines.answers > 0 && lines.answers + line.len() > self.unread.limit
        };
        let lines = self.unread.lines.lock().unwrap();
        let lines = self.unread.changed.wait_while(lines, full).unwrap();
        self.add(lines, Line::Answer(line)).map(drop)
    }

    /// Answers with files, and waits until the client has them or is gone. Not with the sessions
    /// held.
    pub(super) fn answer_with_files(&self, response: Response) -> std::io::Result<()> {
        let lines = self.unread.lines.lock().unwrap();
        let last = self.add(lines, Line::Files(Box::new(response)))?;
        let waits = |lines: &mut Lines| !lines.left && lines.written < last;
        let lines = self.unread.lines.lock().unwrap();
        drop(self.unread.changed.wait_while(lines, waits).unwrap());
        Ok(())
    }

    /// Waits until all that was said is written, at most `within`: before the process ends.
    pub(super) fn settle(&self, within: Duration) {
        let waits = |lines: &mut Lines| !lines.left && lines.written < lines.said;
        let lines = self.unread.lines.lock().unwrap();
        let _ = (self.unread.changed).wait_timeout_while(lines, within, waits);
    }

    /// Its number among the lines said.
    fn add(&self, mut lines: MutexGuard<'_, Lines>, line: Line) -> std::io::Result<u64> {
        if lines.left {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        match &line {
            Line::Event(line) => lines.events += line.len(),
            Line::Answer(line) => lines.answers += line.len(),
            Line::Files(_) => {}
        }
        lines.waiting.push_back(line);
        lines.said += 1;
        self.unread.changed.notify_all();
        Ok(lines.said)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.unread.lines.lock().unwrap().ended = true;
        self.unread.changed.notify_all();
    }
}

impl Lines {
    /// What it had not read is dropped, never a line of it in the middle.
    fn leave(&mut self) {
        self.left = true;
        self.waiting.clear();
    }
}

impl Unread {
    /// Writes each line, awaited, until nobody speaks to the client or it is left. A client that is
    /// left finds the end after the last whole line: it knows that it missed something.
    fn write_to(&self, mut output: Output) {
        loop {
            let lines = self.lines.lock().unwrap();
            let idle = |lines: &mut Lines| lines.waiting.is_empty() && !lines.ended && !lines.left;
            let mut lines = self.changed.wait_while(lines, idle).unwrap();
            let Some(line) = lines.waiting.pop_front() else {
                break;
            };
            drop(lines);
            let written = line.write_to(&mut output);
            let mut lines = self.lines.lock().unwrap();
            match &line {
                Line::Event(line) => lines.events -= line.len(),
                Line::Answer(line) => lines.answers -= line.len(),
                Line::Files(_) => {}
            }
            lines.written += 1;
            if written.is_err() {
                lines.leave();
            }
            self.changed.notify_all();
        }
        // The reader of its socket ends too. On the standard streams, its client is gone when
        // stdin ends.
        if let Output::Socket(socket) = &output
            && self.lines.lock().unwrap().left
        {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Line {
    fn write_to(&self, output: &mut Output) -> std::io::Result<()> {
        match self {
            Line::Event(line) | Line::Answer(line) => {
                output.write_all(line)?;
                output.write_all(b"\n")
            }
            Line::Files(response) => {
                let mut output = BufWriter::new(output);
                serde_json::to_writer(&mut output, response)?;
                output.write_all(b"\n")?;
                output.flush()
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A client and the end it reads, `limit` bytes of events and of answers unread at most.
    fn client(limit: usize) -> (Writer, BufReader<std::io::PipeReader>) {
        let (read, write) = std::io::pipe().unwrap();
        let output = Output::Stdio(File::from(std::os::fd::OwnedFd::from(write)));
        (Writer::bounded(output, limit), BufReader::new(read))
    }

    fn answer(id: u64, bytes: usize) -> Response {
        Response::of(id, Ok(json!("x".repeat(bytes))))
    }

    /// More than a pipe holds, on every platform.
    const LONG: usize = 256 * 1024;

    #[test]
    fn whoever_speaks_never_waits_for_the_client_and_it_reads_all_in_order() {
        let (writer, read) = client(100 * LONG);
        let started = Instant::now();
        for n in 0..20u64 {
            writer.say(vec![b'a' + n as u8; LONG]).unwrap();
            writer.answer(&answer(n, LONG)).unwrap();
        }
        writer.settle(Duration::from_millis(50));
        assert!(started.elapsed() < Duration::from_secs(5));
        // What was said before the end is written, then it ends.
        drop(writer);
        let lines: Vec<String> = read.lines().map(Result::unwrap).collect();
        assert_eq!(lines.len(), 40);
        for (n, pair) in lines.chunks(2).enumerate() {
            assert!(pair[0].len() == LONG && pair[0].starts_with((b'a' + n as u8) as char));
            assert!(pair[1].starts_with(&format!("{{\"id\":{n},")));
        }
    }

    /// Left, it is told nothing more, and finds the end after a whole line.
    #[test]
    fn a_client_that_leaves_too_many_events_unread_is_left() {
        let (writer, mut read) = client(4 * LONG);
        let said = (0..).take_while(|_| writer.say(vec![b'e'; LONG]).is_ok());
        let said = said.count();
        // Those of the limit, and the one its thread had begun when it was counted no more.
        assert!((4..=5).contains(&said), "{said}");
        assert!(writer.answer(&answer(1, 1)).is_err());
        writer.settle(Duration::from_secs(60));
        let mut all = String::new();
        read.read_to_string(&mut all).unwrap();
        let lines: Vec<&str> = all.split_terminator('\n').collect();
        assert!(all.ends_with('\n') && lines.iter().all(|line| line.len() == LONG));
        assert!(lines.len() < said, "{}", lines.len());
    }

    /// Answers wait for room and cut nobody: a client that asks for much and reads slowly is one
    /// that reads. Its events do not wait behind them.
    #[test]
    fn an_answer_waits_for_room_where_an_event_does_not() {
        let (writer, mut read) = client(2 * LONG);
        let (done, answered) = channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                for n in 0..6 {
                    writer.answer(&answer(n, LONG)).unwrap();
                    done.send(n).unwrap();
                }
            });
            let mut last = 0;
            while let Ok(n) = answered.recv_timeout(Duration::from_millis(300)) {
                last = n;
            }
            assert!(last < 5, "{last}");
            writer.say(b"event".to_vec()).unwrap();
            let mut seen = Vec::new();
            for _ in 0..7 {
                let mut line = String::new();
                read.read_line(&mut line).unwrap();
                seen.push(line.contains("event"));
            }
            assert_eq!(seen.iter().filter(|event| **event).count(), 1);
        });
    }

    #[test]
    fn files_are_waited_for_until_they_are_read_or_their_client_is_gone() {
        let (writer, mut read) = client(LONG);
        thread::scope(|scope| {
            let sent = scope.spawn(|| writer.answer_with_files(answer(7, 8 * LONG)));
            thread::sleep(Duration::from_millis(100));
            assert!(!sent.is_finished());
            // Meanwhile the others speak.
            writer.say(b"event".to_vec()).unwrap();
            let mut line = String::new();
            read.read_line(&mut line).unwrap();
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["result"].as_str().unwrap().len(), 8 * LONG);
            sent.join().unwrap().unwrap();
            let sent = scope.spawn(|| writer.answer_with_files(answer(8, 8 * LONG)));
            thread::sleep(Duration::from_millis(100));
            drop(read);
            sent.join().unwrap().unwrap();
        });
        assert!(writer.say(b"event".to_vec()).is_err());
    }
}
