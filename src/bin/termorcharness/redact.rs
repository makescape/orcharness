//! Bench binary: once a bench secret is read, every byte written to this process's standard
//! output and error, by it or by a child that shares them, passes through a filter that
//! replaces the secrets with `*` before it reaches whatever the shell redirected them to
//! (`termorcharness.txt` in a trial). The journal and the model already get masked values;
//! this covers what the command prints, an engine's diagnostic included.
// Without `tbench`, only `release` is built, for its test.
#![cfg_attr(not(feature = "tbench"), allow(dead_code))]
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, RawFd};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Bytes of `pending` that can leave now, every secret replaced; keeps back only a tail
/// that may be the start of a secret, until more comes or `eof`.
pub fn release(pending: &mut Vec<u8>, secrets: &[Vec<u8>], eof: bool) -> Vec<u8> {
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        let mut at = 0;
        while let Some(found) = pending[at..]
            .windows(secret.len())
            .position(|w| w == secret.as_slice())
        {
            let start = at + found;
            pending[start..start + secret.len()].fill(b'*');
            at = start + secret.len();
        }
    }
    let held = if eof {
        0
    } else {
        (1..pending
            .len()
            .min(secrets.iter().map(Vec::len).max().unwrap_or(0)))
            .rev()
            .find(|&k| {
                let tail = &pending[pending.len() - k..];
                secrets.iter().any(|s| s.starts_with(tail))
            })
            .unwrap_or(0)
    };
    let rest = pending.split_off(pending.len() - held);
    std::mem::replace(pending, rest)
}

struct Stream {
    fd: RawFd,
    /// Where `fd` pointed before, to put it back at the end.
    restore: RawFd,
    done: mpsc::Receiver<()>,
    thread: JoinHandle<()>,
}

/// While alive, standard output and error are filtered; dropped, they are put back and
/// what is still in the pipes is written out (two seconds at most, should a child left
/// behind keep a pipe open).
pub struct Redaction(Vec<Stream>);

fn check(result: libc::c_int) -> std::io::Result<libc::c_int> {
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

pub fn install(secrets: &[String]) -> std::io::Result<Redaction> {
    let secrets: Vec<Vec<u8>> = secrets.iter().map(|s| s.as_bytes().to_vec()).collect();
    let mut streams = Vec::new();
    for fd in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        // SAFETY: plain descriptor calls on descriptors this function owns or duplicates.
        unsafe {
            let restore = check(libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3))?;
            let target = check(libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3))?;
            let mut pipe = [0; 2];
            check(libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC))?;
            check(libc::dup2(pipe[1], fd))?;
            libc::close(pipe[1]);
            let mut reader = std::fs::File::from_raw_fd(pipe[0]);
            let mut writer = std::fs::File::from_raw_fd(target);
            let secrets = secrets.clone();
            let (sent, done) = mpsc::channel();
            let thread = std::thread::spawn(move || {
                let (mut pending, mut buffer) = (Vec::new(), [0u8; 8192]);
                loop {
                    let read = reader.read(&mut buffer).unwrap_or(0);
                    pending.extend_from_slice(&buffer[..read]);
                    let _ = writer.write_all(&release(&mut pending, &secrets, read == 0));
                    if read == 0 {
                        break;
                    }
                }
                let _ = sent.send(());
            });
            streams.push(Stream {
                fd,
                restore,
                done,
                thread,
            });
        }
    }
    Ok(Redaction(streams))
}

impl Drop for Redaction {
    fn drop(&mut self) {
        let _ = std::io::stdout().flush();
        for stream in self.0.drain(..) {
            // SAFETY: puts back the descriptor saved by `install`, closing the pipe's end.
            unsafe {
                libc::dup2(stream.restore, stream.fd);
                libc::close(stream.restore);
            }
            if stream.done.recv_timeout(Duration::from_secs(2)).is_ok() {
                let _ = stream.thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_cut_between_two_writes_is_replaced_and_nothing_else_waits() {
        let secrets = [b"SECRET".to_vec()];
        let mut pending = b"one SEC".to_vec();
        assert_eq!(release(&mut pending, &secrets, false), b"one ");
        pending.extend_from_slice(b"RET two SE");
        assert_eq!(release(&mut pending, &secrets, false), b"****** two ");
        pending.extend_from_slice(b"x");
        assert_eq!(release(&mut pending, &secrets, false), b"SEx");
        pending.extend_from_slice(b"end S");
        assert_eq!(release(&mut pending, &secrets, true), b"end S");
        assert!(pending.is_empty());
    }
}
