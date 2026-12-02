//! Harness ↔ kernel protocol: length-prefixed JSON frames.
//!
//! The harness writes on the kernel's fd 3 and reads its fd 4. Each frame is a
//! big-endian `u32` length followed by that many bytes of UTF-8 JSON. The
//! channels are created at spawn: the kernel never listens on a socket.
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Read, Write};

pub const PROTOCOL_VERSION: u32 = 1;
/// Upper bound shared with `kernel/termorcharness_kernel.py`; larger frames are a protocol error.
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
/// Longest side of an image sent to the model (`termorcharness.show`), in pixels: the
/// size Claude reads without downscaling it. Shared with `kernel/termorcharness_kernel.py`,
/// which shrinks a larger image when it can; the harness refuses one still larger.
pub const MAX_IMAGE_EDGE: u32 = 1568;
/// Largest encoded image sent to the model, in bytes. Shared with the kernel; in
/// base64 it stays well under [`MAX_FRAME_BYTES`].
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const _: () = assert!(MAX_IMAGE_BYTES.div_ceil(3) * 4 + 1024 < MAX_FRAME_BYTES);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToKernel {
    Init {
        protocol: u32,
        task_id: String,
        worktree: String,
        /// Optional `termorcharness` helpers this task has (`service`: flag `secrets.broker`).
        /// Left out when empty, so a kernel without one gets the frame it always got.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        helpers: Vec<String>,
        /// Where the kernel keeps a cell's whole output once it is long (its own
        /// scratch directory): the kernel creates and writes it, never the harness.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outputs: Option<String>,
    },
    Exec {
        id: u64,
        code: String,
    },
    Interrupt {
        id: u64,
    },
    HostReply {
        id: u64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The harness's word on a `pending` kept output: renamed `<number>.txt`, or deleted.
    KeepOutput {
        number: u64,
        keep: bool,
    },
    /// Between cells: pickle the namespace into `path` (a file of the kernel's own
    /// scratch directory), at most `limit` bytes of values. Answered by [`FromKernel::Saved`].
    Snapshot {
        id: u64,
        path: String,
        limit: u64,
        /// How long the harness waits for it: a snapshot that took longer is not
        /// tried again by the kernel until a name is bound to another object.
        budget_ms: u64,
    },
    /// Right after `ready`: load the snapshot the harness copied to `path`, only if its
    /// bytes hash to `sha256`. Answered by [`FromKernel::Restored`].
    Restore {
        id: u64,
        path: String,
        sha256: String,
        limit: u64,
    },
    Shutdown,
}

/// A name the snapshot left out or could not load. A closed reason only: the
/// harness composes the sentence itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateSkip {
    pub name: String,
    pub reason: SkipReason,
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecStatus {
    Ok,
    Error,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromKernel {
    Ready {
        protocol: u32,
        python: String,
        pid: u32,
    },
    Output {
        exec_id: u64,
        stream: Stream,
        text: String,
    },
    HostCall {
        id: u64,
        exec_id: u64,
        method: String,
        #[serde(default)]
        params: Value,
    },
    Result {
        exec_id: u64,
        status: ExecStatus,
        #[serde(default)]
        value: Option<String>,
        #[serde(default)]
        error: Option<String>,
        duration_ms: u64,
        /// The cell's output past `OUTPUT_KEEP_FROM` bytes, kept by the kernel.
        /// Any other status than those listed fails the frame.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kept_output: Option<KeptOutput>,
    },
    /// The answer to [`ToKernel::Snapshot`]. `failed`: nothing was written.
    Saved {
        id: u64,
        #[serde(default)]
        saved: Vec<String>,
        #[serde(default)]
        skipped: Vec<StateSkip>,
        #[serde(default)]
        bytes: u64,
        #[serde(default)]
        sha256: String,
        #[serde(default)]
        failed: bool,
        /// Not tried: the same namespace as a snapshot that went past `budget_ms`.
        #[serde(default)]
        slow: bool,
    },
    /// The answer to [`ToKernel::Restore`]. `refused`: the file did not match its
    /// hash, or was larger than the limit; nothing was loaded.
    Restored {
        id: u64,
        #[serde(default)]
        restored: Vec<String>,
        #[serde(default)]
        failed: Vec<StateSkip>,
        #[serde(default)]
        refused: bool,
    },
}

/// What the kernel kept of a cell's output (stdout and stderr as the harness
/// received them), in a file of its scratch directory (`_KeptOutput` in
/// `kernel/termorcharness_kernel.py`). Numbers and a closed status only: the kernel
/// runs untrusted code, so the harness composes any path and sentence itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptOutput {
    /// The file's number, for a `pending` file only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    /// Bytes the cell wrote, as far as the harness received them.
    pub bytes: u64,
    /// Older kept files deleted to stay within the task's total.
    #[serde(default)]
    pub removed: u32,
    pub status: KeptStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeptStatus {
    /// Written as `<number>.part`, kept only once the harness says so ([`ToKernel::KeepOutput`]).
    Pending,
    /// No safe way to open the directory on this platform (no `dir_fd`, Windows).
    Unsupported,
    /// The directory is a link, meets the worktree, or moved: nothing kept.
    Unsafe,
    /// A write failed (disk full): the partial file was deleted.
    Failed,
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("E/S du canal : {0}")]
    Io(#[from] io::Error),
    #[error("trame tronquée (fin de flux au milieu d'une trame)")]
    Truncated,
    #[error("trame de {0} octets, limite {MAX_FRAME_BYTES}")]
    TooLarge(usize),
    #[error("JSON invalide : {0}")]
    Json(#[from] serde_json::Error),
}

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
            outputs: None,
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
                error: Some("refusé".into()),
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
                kept_output: None,
            }
        );
        let raw = br#"{"type":"result","exec_id":4,"status":"ok","value":null,"error":null,"duration_ms":1,"kept_output":{"number":3,"bytes":40000,"removed":1,"status":"pending"}}"#;
        let message: FromKernel = serde_json::from_slice(raw).unwrap();
        let FromKernel::Result { kept_output, .. } = message else {
            panic!("{message:?}")
        };
        assert_eq!(
            kept_output,
            Some(KeptOutput {
                number: Some(3),
                bytes: 40000,
                removed: 1,
                status: KeptStatus::Pending,
            })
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
