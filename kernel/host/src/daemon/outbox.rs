//! One queue and one writer thread per client: whoever produces a line never waits on it.
use serde::Serialize;
use std::io::Write;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::time::Duration;

enum Item {
    Line(Vec<u8>),
    Flush(SyncSender<()>),
}

type Close = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
/// Output queue for one daemon client, shared by responses and notifications.
pub struct Outbox {
    queue: SyncSender<Item>,
    close: Close,
}

impl Outbox {
    /// `close` must end the connection: the client then reloads from the journal.
    pub fn spawn(
        mut out: impl Write + Send + 'static,
        capacity: usize,
        close: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let (queue, items) = sync_channel(capacity);
        let close: Close = Arc::new(close);
        let closer = Arc::clone(&close);
        std::thread::spawn(move || {
            for item in items {
                match item {
                    Item::Line(line) => {
                        if out.write_all(&line).and_then(|()| out.flush()).is_err() {
                            return closer();
                        }
                    }
                    Item::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        Self { queue, close }
    }

    /// False, and the client disconnected, once it is gone or too far behind.
    pub fn send(&self, value: &impl Serialize) -> bool {
        let Ok(mut line) = serde_json::to_vec(value) else {
            return false;
        };
        line.push(b'\n');
        self.push(Item::Line(line))
    }

    /// Waits for what is queued to be written: the last answer before an exit.
    pub fn flush(&self, wait: Duration) -> bool {
        let (done, written) = sync_channel(1);
        self.push(Item::Flush(done)) && written.recv_timeout(wait).is_ok()
    }

    fn push(&self, item: Item) -> bool {
        let sent = self.queue.try_send(item).is_ok();
        if !sent {
            (self.close)();
        }
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::Mutex;
    use std::time::Instant;

    /// Takes its first line, then never writes again.
    struct Stuck(Receiver<()>);

    impl Write for Stuck {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.recv();
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_full_queue_disconnects_without_blocking() {
        let (_release, stuck) = channel();
        let closed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&closed);
        let out = Outbox::spawn(Stuck(stuck), 2, move || flag.store(true, Ordering::SeqCst));
        let began = Instant::now();
        let refused = (0..10).position(|n| !out.send(&n));
        assert!(refused.is_some_and(|n| n <= 3), "refused at {refused:?}");
        assert!(closed.load(Ordering::SeqCst));
        assert!(began.elapsed() < Duration::from_secs(1));
    }

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn lines_leave_in_the_order_they_were_sent() {
        let written = Shared::default();
        let out = Outbox::spawn(written.clone(), 64, || {});
        for n in 0..50 {
            assert!(out.send(&n));
        }
        assert!(out.flush(Duration::from_secs(5)));
        let expected: String = (0..50).map(|n| format!("{n}\n")).collect();
        assert_eq!(
            String::from_utf8(written.0.lock().unwrap().clone()).unwrap(),
            expected
        );
    }
}
