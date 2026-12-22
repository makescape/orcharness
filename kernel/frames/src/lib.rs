//! Harness ↔ kernel protocol: length-prefixed JSON frames.
//!
//! The harness writes on the kernel's fd 3 and reads its fd 4. Each frame is a
//! big-endian `u32` length followed by that many bytes of UTF-8 JSON. The
//! channels are created at spawn: the kernel never listens on a socket.
#![deny(missing_docs)]

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Read, Write};

/// The version of these frames; `init` and `ready` carry it and must agree.
pub const PROTOCOL_VERSION: u32 = 1;
/// Upper bound shared with `kernel/orcharness_kernel_python.py`; larger frames are a protocol error.
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
/// Longest side of an image sent to the model (`orcharness.show`), in pixels: the
/// size Claude reads without downscaling it. Shared with `kernel/orcharness_kernel_python.py`,
/// which shrinks a larger image when it can; the harness refuses one still larger.
pub const MAX_IMAGE_EDGE: u32 = 1568;
/// Largest encoded image sent to the model, in bytes. Shared with the kernel; in
/// base64 it stays well under [`MAX_FRAME_BYTES`].
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const _: () = assert!(MAX_IMAGE_BYTES.div_ceil(3) * 4 + 1024 < MAX_FRAME_BYTES);

/// What makes a file name secret, for the kernel's audit hook (`taint::secret_name` in
/// `orcharness-kernel-core`): `.env` and `.env.<suffix>` but for the `env_templates`, a name
/// of `names`, or a name with a stem and an extension of `extensions`. Lower case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditNames {
    /// Suffixes of `.env.<suffix>` that are templates, never secret.
    pub env_templates: Vec<String>,
    /// Whole names that are secret.
    pub names: Vec<String>,
    /// Extensions that make a name secret.
    pub extensions: Vec<String>,
}

/// A frame the harness sends to the kernel (fd 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToKernel {
    /// First frame: binds the kernel to its task.
    Init {
        /// [`PROTOCOL_VERSION`] of the harness.
        protocol: u32,
        /// The task the kernel serves.
        task_id: String,
        /// The task's folder, the kernel's working directory.
        worktree: String,
        /// Optional `orcharness` helpers this task has (`service`: flag `secrets.broker`).
        /// Left out when empty, so a kernel without one gets the frame it always got.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        helpers: Vec<String>,
        /// The names of files marked secret whose opening and spawning the kernel reports
        /// (`audit.open`, `audit.spawn`). Left out when absent: nothing is observed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audit: Option<AuditNames>,
    },
    /// Runs one cell of Python.
    Exec {
        /// The cell's number, echoed by its output and result.
        id: u64,
        /// The Python source.
        code: String,
    },
    /// Interrupts the running cell (`KeyboardInterrupt`).
    Interrupt {
        /// The cell to interrupt; ignored if another runs.
        id: u64,
    },
    /// The harness's answer to a [`FromKernel::HostCall`].
    HostReply {
        /// The host call answered.
        id: u64,
        /// `true` with `result`, `false` with `error`.
        ok: bool,
        /// The call's result, on success.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        /// Why the harness refused or failed it, as the cell will raise it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Between cells: pickle the namespace into `path` (a file of the kernel's own
    /// scratch directory), at most `limit` bytes of values. Answered by [`FromKernel::Saved`].
    Snapshot {
        /// The request's number, echoed by the answer.
        id: u64,
        /// The file to write.
        path: String,
        /// Most bytes of pickled values.
        limit: u64,
        /// How long the harness waits for it: a snapshot that took longer is not
        /// tried again by the kernel until a name is bound to another object.
        budget_ms: u64,
        /// Hash of the preceding durable snapshot, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous_sha256: Option<String>,
    },
    /// Right after `ready`: load the snapshot the harness copied to `path`, only if its
    /// bytes hash to `sha256`. Answered by [`FromKernel::Restored`].
    Restore {
        /// The request's number, echoed by the answer.
        id: u64,
        /// The file to load.
        path: String,
        /// The SHA-256 its bytes must have, in hex.
        sha256: String,
        /// Most bytes the file may hold.
        limit: u64,
        /// Bitmap of records deliberately deleted since this snapshot was written.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        excluded: Vec<u8>,
    },
    /// Asks the kernel to exit cleanly.
    Shutdown,
}

/// A name the snapshot left out or could not load. A closed reason only: the
/// harness composes the sentence itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateSkip {
    /// The Python name.
    pub name: String,
    /// Why it was left out.
    pub reason: SkipReason,
}

/// Why a name was left out of a snapshot or a restore.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// A function or class defined in a cell: pickle saves those by reference only.
    DefinedInCell,
    /// `pickle` refused it (an open file, a socket, a lock, a generator…).
    Unpicklable,
    /// Over what was left of the snapshot's cap.
    TooLarge,
    /// An object of a library whose reducer copies it whole in memory (torch…), of no
    /// cheap size: not pickled, so that the snapshot cannot exhaust the kernel's memory.
    SizeUnknown,
    /// Saved, but loading it failed (a library changed, a device is gone).
    LoadFailed,
}

/// Which output stream a text came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// How a cell ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecStatus {
    /// It ran to its end.
    Ok,
    /// It raised an exception.
    Error,
    /// It was interrupted.
    Interrupted,
}

/// A frame the kernel sends to the harness (fd 4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromKernel {
    /// First frame: the kernel is ready for cells.
    Ready {
        /// [`PROTOCOL_VERSION`] of the kernel.
        protocol: u32,
        /// The Python version.
        python: String,
        /// The kernel's process id.
        pid: u32,
    },
    /// Text a running cell printed.
    Output {
        /// The cell.
        exec_id: u64,
        /// Which stream.
        stream: Stream,
        /// The text, as printed.
        text: String,
    },
    /// A request of the cell's code to the harness (`orcharness.write_file`, `orcharness.grep`…).
    HostCall {
        /// The call's number, echoed by [`ToKernel::HostReply`].
        id: u64,
        /// The cell that makes it.
        exec_id: u64,
        /// The host method.
        method: String,
        /// Its parameters.
        #[serde(default)]
        params: Value,
    },
    /// A cell ended.
    Result {
        /// The cell.
        exec_id: u64,
        /// How it ended.
        status: ExecStatus,
        /// The `repr` of its last expression, when it had one.
        #[serde(default)]
        value: Option<String>,
        /// The exception's traceback, when it raised one.
        #[serde(default)]
        error: Option<String>,
        /// How long it ran.
        duration_ms: u64,
    },
    /// Missing records of the preceding snapshot, reported before serialization.
    SnapshotRemoved {
        /// The snapshot request.
        id: u64,
        /// Hex-encoded bitmap in the preceding snapshot's record order.
        bits: String,
    },
    /// The answer to [`ToKernel::Snapshot`]. `failed`: nothing was written.
    Saved {
        /// The request answered.
        id: u64,
        /// The names saved.
        #[serde(default)]
        saved: Vec<String>,
        /// The names left out, with their reason.
        #[serde(default)]
        skipped: Vec<StateSkip>,
        /// Size of the file written.
        #[serde(default)]
        bytes: u64,
        /// SHA-256 of the file written, in hex.
        #[serde(default)]
        sha256: String,
        /// `true` when nothing was written.
        #[serde(default)]
        failed: bool,
        /// Not tried: the same namespace as a snapshot that went past `budget_ms`.
        #[serde(default)]
        slow: bool,
    },
    /// The answer to [`ToKernel::Restore`]. `refused`: the file did not match its
    /// hash, or was larger than the limit; nothing was loaded.
    Restored {
        /// The request answered.
        id: u64,
        /// The names loaded.
        #[serde(default)]
        restored: Vec<String>,
        /// The names that could not load, with their reason.
        #[serde(default)]
        failed: Vec<StateSkip>,
        /// `true` when nothing was loaded.
        #[serde(default)]
        refused: bool,
    },
}

/// Why a frame could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The channel failed.
    #[error("channel I/O: {0}")]
    Io(#[from] io::Error),
    /// The stream ended inside a frame.
    #[error("truncated frame (end of stream in the middle of a frame)")]
    Truncated,
    /// The frame is larger than [`MAX_FRAME_BYTES`].
    #[error("frame of {0} bytes, limit {MAX_FRAME_BYTES}")]
    TooLarge(usize),
    /// The payload is not the JSON expected.
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// Writes one frame: its length, then its JSON, in a single write.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, message: &T) -> Result<(), FrameError> {
    let payload = serde_json::to_vec(message)?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge(payload.len()));
    }
    // One buffer, one write_all: a frame is never interleaved with another.
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&payload);
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

/// `Ok(None)` is a clean end of stream between two frames.
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<Option<T>, FrameError> {
    let mut header = [0u8; 4];
    let mut filled = 0;
    while filled < header.len() {
        match reader.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    let length = u32::from_be_bytes(header) as usize;
    if length > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge(length));
    }
    let mut payload = vec![0u8; length];
    reader
        .read_exact(&mut payload)
        .map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => FrameError::Truncated,
            _ => FrameError::Io(e),
        })?;
    Ok(Some(serde_json::from_slice(&payload)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn encode<T: Serialize>(message: &T) -> Vec<u8> {
        let mut buffer = Vec::new();
        write_frame(&mut buffer, message).unwrap();
        buffer
    }

    #[test]
    fn an_init_without_helpers_is_the_frame_kernels_always_got() {
        let init = |helpers: Vec<String>| ToKernel::Init {
            protocol: 1,
            task_id: "t".into(),
            worktree: "/w".into(),
            helpers,
            audit: None,
        };
        assert_eq!(
            serde_json::to_string(&init(Vec::new())).unwrap(),
            r#"{"type":"init","protocol":1,"task_id":"t","worktree":"/w"}"#
        );
        assert_eq!(
            serde_json::to_string(&init(vec!["service".into()])).unwrap(),
            r#"{"type":"init","protocol":1,"task_id":"t","worktree":"/w","helpers":["service"]}"#
        );
        let old: ToKernel =
            serde_json::from_str(r#"{"type":"init","protocol":1,"task_id":"t","worktree":"/w"}"#)
                .unwrap();
        assert_eq!(old, init(Vec::new()));
    }

    #[test]
    fn frames_round_trip_and_stop_cleanly_at_end_of_stream() {
        let messages = vec![
            ToKernel::Exec {
                id: 7,
                code: "x = 'é'\nx".into(),
            },
            ToKernel::HostReply {
                id: 1,
                ok: false,
                result: None,
                error: Some("refused".into()),
            },
            ToKernel::Shutdown,
        ];
        let bytes: Vec<u8> = messages.iter().flat_map(encode).collect();
        let mut reader = Cursor::new(bytes);
        for expected in &messages {
            let got: ToKernel = read_frame(&mut reader).unwrap().unwrap();
            assert_eq!(&got, expected);
        }
        assert!(read_frame::<_, ToKernel>(&mut reader).unwrap().is_none());
    }

    #[test]
    fn kernel_messages_match_the_python_wire_format() {
        let raw = br#"{"type":"result","exec_id":3,"status":"interrupted","value":null,"error":"stop","duration_ms":12}"#;
        let mut frame = (raw.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(raw);
        let message: FromKernel = read_frame(&mut Cursor::new(frame)).unwrap().unwrap();
        assert_eq!(
            message,
            FromKernel::Result {
                exec_id: 3,
                status: ExecStatus::Interrupted,
                value: None,
                error: Some("stop".into()),
                duration_ms: 12,
            }
        );
    }

    #[test]
    fn eof_inside_header_or_payload_is_truncation() {
        let full = encode(&ToKernel::Shutdown);
        for cut in [1, 3, 5, full.len() - 1] {
            let result = read_frame::<_, ToKernel>(&mut Cursor::new(&full[..cut]));
            assert!(matches!(result, Err(FrameError::Truncated)), "cut at {cut}");
        }
    }

    #[test]
    fn oversized_length_is_rejected_before_allocating() {
        let frame = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes();
        let result = read_frame::<_, ToKernel>(&mut Cursor::new(frame));
        assert!(matches!(result, Err(FrameError::TooLarge(_))));
    }

    #[test]
    fn arbitrary_bytes_never_panic_the_decoder() {
        // Deterministic xorshift: a cheap fuzz pass that runs on every `cargo test`.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..2_000 {
            let mut bytes = Vec::new();
            for _ in 0..(state % 64) {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                bytes.push(state as u8);
            }
            // Keep declared lengths small so the test explores parsing, not allocation.
            if bytes.len() >= 4 {
                bytes[0] = 0;
                bytes[1] = 0;
            }
            let mut reader = Cursor::new(bytes);
            while let Ok(Some(_)) = read_frame::<_, FromKernel>(&mut reader) {}
        }
    }
}
