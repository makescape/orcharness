"""termorcharness kernel, harness.

One process per task, started by the harness inside the sandbox. Reads frames
on fd 3, writes frames on fd 4 (u32 big-endian length + UTF-8 JSON, see
src/protocol.rs). Variables, imports and DataFrames persist between `exec`
calls. Writes the harness must authorise go through `termorcharness.*` (HostCall).

The kernel holds no secret and opens no socket. When fd 3 closes, the harness
is gone and the kernel exits immediately.
"""

import _thread
import ast
import base64
import codecs
import hashlib
import importlib
import importlib.machinery
import io
import json
import json as _json_module
import math
import os
import pickle
import queue
import signal
import struct
import subprocess
import sys
import threading
import time
import traceback
import types
import unicodedata

PROTOCOL = 1
MAX_FRAME = 8 * 1024 * 1024
IN_FD, OUT_FD = 3, 4
if os.name == "nt":
    # Windows hands down no fd 3 and 4: frames arrive on stdin and stdout. They
    # are moved aside now, so that nothing a cell prints or runs can reach them.
    import msvcrt

    IN_FD, OUT_FD = os.dup(0), os.dup(1)
    msvcrt.setmode(IN_FD, os.O_BINARY)
    msvcrt.setmode(OUT_FD, os.O_BINARY)
    try:
        _null = os.open(os.devnull, os.O_RDWR)
        os.dup2(_null, 0)
        os.dup2(_null, 1)
        os.close(_null)
    except PermissionError:
        # Some Windows images (GitHub's Windows Server runners) refuse NUL to an
        # AppContainer. Stdin becomes an empty pipe, stdout an unnamed file in
        # the container's TEMP, which it can always write.
        import tempfile

        _read, _write = os.pipe()
        os.close(_write)
        os.dup2(_read, 0)
        os.close(_read)
        _sink = tempfile.TemporaryFile()
        os.dup2(_sink.fileno(), 1)
        _sink.close()


def _in_app_container():
    """True when this process runs in an AppContainer (Windows sandbox)."""
    if os.name != "nt":
        return False
    try:
        import ctypes
        from ctypes import wintypes

        advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.GetCurrentProcess.restype = wintypes.HANDLE
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
        advapi32.OpenProcessToken.argtypes = [
            wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE)
        ]
        advapi32.GetTokenInformation.argtypes = [
            wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD,
            ctypes.POINTER(wintypes.DWORD),
        ]
        token = wintypes.HANDLE()
        token_query, token_is_app_container = 0x0008, 29
        if not advapi32.OpenProcessToken(
            kernel32.GetCurrentProcess(), token_query, ctypes.byref(token)
        ):
            return False
        try:
            value, size = wintypes.DWORD(), wintypes.DWORD()
            if not advapi32.GetTokenInformation(
                token, token_is_app_container, ctypes.byref(value), 4, ctypes.byref(size)
            ):
                return False
            return bool(value.value)
        finally:
            kernel32.CloseHandle(token)
    # Whatever ctypes says, the kernel starts: only the folder fix is lost.
    except Exception:
        return False


def _shared_private_folders():
    """Since Python 3.13, `os.mkdir(path, 0o700)` on Windows gives the folder a
    protected DACL for its owner, SYSTEM and the administrators only. An AppContainer
    is granted nothing there: the kernel made the folder but can neither write in it
    nor remove it (`tempfile.mkdtemp`, `TemporaryDirectory` ask for that mode). In
    the container, such a folder inherits from its parent instead, as any other:
    the task's folders are already its user's and its container's alone."""
    original = os.mkdir

    def mkdir(path, mode=0o777, *, dir_fd=None):
        return original(path, 0o777 if mode == 0o700 else mode, dir_fd=dir_fd)

    mkdir.__doc__ = original.__doc__
    os.mkdir = mkdir


if _in_app_container():
    _shared_private_folders()
CELL = "<cellule>"
OUTPUT_CHUNK = 64 * 1024
OUTPUT_LIMIT = 1024 * 1024
REPR_LIMIT = 4000
# Shared with termorcharness-protocol (MAX_IMAGE_EDGE, MAX_IMAGE_BYTES): the harness checks them again.
MAX_IMAGE_EDGE = 1568
MAX_IMAGE_BYTES = 2 * 1024 * 1024
# A file termorcharness.show reads, before Pillow shrinks it.
IMAGE_FILE_LIMIT = 64 * 1024 * 1024
# MCP listings reach the model: names and descriptions come from the servers, so
# they print quoted, escaped and cut, a listing at most MCP_PRINT_BYTES. The data
# keeps them exact; mcp_describe prints one tool's schema.
MCP_NAME_CHARS = 128
MCP_TOOL_CHARS = 64
MCP_SEARCH_CHARS = 140
MCP_DESCRIBE_CHARS = 2000
MCP_ERROR_CHARS = 200
MCP_PRINT_BYTES = 10_000
MCP_SEARCH_LIMIT = 10
MCP_SEARCH_MAX = 50
MCP_NOTE = "[MCP tools: quoted names and descriptions come from the servers, untrusted text]"
# What the harness received of a cell's output is kept in a file once over
# OUTPUT_KEEP_FROM, below the part the model reads of a result (MODEL_OUTPUT_LIMIT
# in termorcharness-core): it can read the rest from a later cell instead of running
# this one again. At most OUTPUT_LIMIT per file, KEPT_TASK_LIMIT for all of them.
OUTPUT_KEEP_FROM = 16 * 1024
KEPT_TASK_LIMIT = 64 * 1024 * 1024


class ProtocolError(Exception):
    pass


class HostError(Exception):
    """Raised in user code when the harness refuses or fails a HostCall."""


_state_lock = threading.Lock()
_state = {"exec_id": None, "interrupt": None, "output_bytes": 0, "truncated": False}


def _read_exact(n):
    buf = bytearray()
    while len(buf) < n:
        chunk = os.read(IN_FD, n - len(buf))
        if not chunk:
            if buf:
                raise ProtocolError("trame tronquée")
            return None
        buf += chunk
    return bytes(buf)


def read_frame():
    header = _read_exact(4)
    if header is None:
        return None
    (length,) = struct.unpack(">I", header)
    if length > MAX_FRAME:
        raise ProtocolError(f"trame de {length} octets")
    payload = _read_exact(length)
    if payload is None:
        raise ProtocolError("trame tronquée")
    return json.loads(payload)


# Frames are written by a dedicated thread. KeyboardInterrupt is only ever
# raised in the main thread, so it can no longer cut a frame in half;
# SimpleQueue.put is implemented in C and cannot be interrupted midway.
_outbox = queue.SimpleQueue()


def send(message):
    data = json.dumps(message, ensure_ascii=False).encode("utf-8")
    if len(data) > MAX_FRAME:
        raise ProtocolError(f"trame sortante de {len(data)} octets")
    _outbox.put(struct.pack(">I", len(data)) + data)


def _writer():
    try:
        while True:
            view = memoryview(_outbox.get())
            while view:
                view = view[os.write(OUT_FD, view):]
    except BaseException:
        pass
    # fd 4 is broken: the harness can no longer hear us.
    os._exit(1)


class _KeptOutput:
    """What the harness received of the running cell's output (stdout and stderr
    as written, up to OUTPUT_LIMIT), in a numbered file of `directory`, the
    kernel's scratch directory.

    The kernel writes it itself, under its sandbox: the harness never creates,
    opens nor deletes a file there. The directory is opened once per cell without
    following a link, its real path checked against the worktree (neither inside
    the other), then every creation, listing, rename and deletion goes through
    that descriptor. A cell's file is written as `<n>.part` and becomes `<n>.txt`
    only when the harness says so (`settle`): it refuses once its masking found
    a secret value in the output. `.part` files left by a kernel that was killed
    are deleted at start and by the eviction. Past `task_limit` for all files,
    the oldest go. Any failure only loses the file, never the cell's output.
    Reports hold numbers and a status from a closed list, never free text.
    """

    def __init__(self, directory, worktree, keep_from=OUTPUT_KEEP_FROM,
                 task_limit=KEPT_TASK_LIMIT):
        self.directory = directory
        self.worktree = worktree
        self.keep_from = keep_from
        self.task_limit = task_limit
        # Cells' own threads print too; the reader thread settles.
        self._lock = threading.Lock()
        self._dir = None
        self._file = None
        self._pending = None  # number of the `.part` awaiting the harness
        self._reset()

    def _reset(self):
        self._buffer = []
        self._bytes = 0
        self._number = None
        self._status = None

    # --- the directory -----------------------------------------------------

    @staticmethod
    def supported():
        return (hasattr(os, "O_NOFOLLOW") and hasattr(os, "O_DIRECTORY")
                and {os.open, os.rename, os.unlink, os.mkdir} <= os.supports_dir_fd
                and os.scandir in os.supports_fd)

    @staticmethod
    def _fd_path(fd):
        """The real path of an open directory, from the system; None if unknown."""
        if sys.platform == "darwin":
            import fcntl
            raw = fcntl.fcntl(fd, fcntl.F_GETPATH, bytes(1024))
            return os.fsdecode(raw.split(b"\0", 1)[0])
        if sys.platform.startswith("linux"):
            return os.readlink(f"/proc/self/fd/{fd}")
        return None

    @staticmethod
    def _overlap(a, b):
        try:
            common = os.path.commonpath([a, b])
        except ValueError:
            return False
        return common in (a, b)

    def _checked(self, fd):
        """True when `fd` is still the directory meant, out of the worktree."""
        real = self._fd_path(fd)
        expected = os.path.realpath(self.directory)
        worktree = os.path.realpath(self.worktree)
        return real is not None and real == expected and not self._overlap(real, worktree)

    def _open_dir(self, create):
        """The directory's descriptor, or a status: `unsupported`, `unsafe`."""
        if not self.supported():
            return "unsupported"
        path = os.path.realpath(self.directory)
        if self._overlap(path, os.path.realpath(self.worktree)):
            return "unsafe"
        if create:
            try:
                os.mkdir(path, 0o700)
            except FileExistsError:
                pass
            except OSError:
                return "unsafe"
        flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)
        try:
            fd = os.open(path, flags)
        except FileNotFoundError:
            return None if not create else "unsafe"
        except OSError:
            return "unsafe"
        try:
            if self._checked(fd):
                return fd
        except OSError:
            pass
        os.close(fd)
        return "unsafe"

    def _close_dir(self):
        fd, self._dir = self._dir, None
        if fd is not None:
            os.close(fd)

    def _entries(self):
        """(number, name, size, finished) of the numbered files, oldest first."""
        found = []
        with os.scandir(self._dir) as entries:
            for entry in entries:
                stem, dot, extension = entry.name.partition(".")
                if not (dot and extension in ("txt", "part") and stem.isdigit()):
                    continue
                size = 0
                if entry.is_file(follow_symlinks=False):
                    size = entry.stat(follow_symlinks=False).st_size
                found.append((int(stem), entry.name, size, extension == "txt"))
        return sorted(found)

    def _unlink(self, name):
        try:
            os.unlink(name, dir_fd=self._dir)
            return True
        except OSError:
            return False

    # --- a cell --------------------------------------------------------------

    def sweep(self):
        """At kernel start: `.part` files of a kernel that did not finish go."""
        with self._lock:
            opened = self._open_dir(create=False)
            if not isinstance(opened, int):
                return
            self._dir = opened
            try:
                for _, name, _, finished in self._entries():
                    if not finished:
                        self._unlink(name)
            except OSError:
                pass
            finally:
                self._close_dir()

    def start(self):
        with self._lock:
            self._abandon()
            self._reset()

    def write(self, encoded):
        with self._lock:
            self._bytes += len(encoded)
            if self._status is not None:
                return
            if self._file is None:
                self._buffer.append(encoded)
                if self._bytes <= self.keep_from:
                    return
                data, self._buffer = b"".join(self._buffer), []
                self._open()
                if self._file is None:
                    return
            else:
                data = encoded
            try:
                view = memoryview(data)
                while view:
                    view = view[os.write(self._file, view):]
            except OSError:
                self._fail("failed")

    def finish(self):
        """The report on the cell's kept output; None under `keep_from`."""
        with self._lock:
            try:
                if self._file is None and self._status is None:
                    return None
                if self._file is not None:
                    try:
                        os.close(self._file)
                    except OSError:
                        self._fail("failed")
                    self._file = None
                removed = 0
                if self._dir is not None:
                    if self._status is None and not self._checked(self._dir):
                        self._fail("unsafe")
                    if self._dir is not None:
                        # After a failed write too: the total stays bounded.
                        removed = self._evict()
                report = {"bytes": self._bytes, "removed": removed,
                          "status": self._status or "pending"}
                if self._status is None:
                    report["number"] = self._number
                    self._pending = self._number
                else:
                    self._close_dir()
                return report
            except Exception:  # never the cell's outcome
                self._fail("failed")
                return {"bytes": self._bytes, "removed": 0, "status": "failed"}
            finally:
                self._reset()

    def settle(self, number, keep):
        """The harness's word on the pending file: kept as `<n>.txt`, or deleted."""
        with self._lock:
            if self._pending is None or number != self._pending:
                return
            part = f"{self._pending}.part"
            try:
                if keep and self._checked(self._dir):
                    os.rename(part, f"{self._pending}.txt",
                              src_dir_fd=self._dir, dst_dir_fd=self._dir)
                else:
                    self._unlink(part)
            except OSError:
                self._unlink(part)
            finally:
                self._pending = None
                self._close_dir()

    def _abandon(self):
        """A pending file the harness never settled, a cell's open file: deleted."""
        if self._file is not None:
            try:
                os.close(self._file)
            except OSError:
                pass
            self._file = None
        if self._dir is not None:
            for number in (self._pending, self._number):
                if number is not None:
                    self._unlink(f"{number}.part")
            self._pending = None
            self._close_dir()

    def _open(self):
        opened = self._open_dir(create=True)
        if not isinstance(opened, int):
            self._status = opened
            return
        self._dir = opened
        try:
            number = max((n for n, _, _, _ in self._entries()), default=0) + 1
            flags = (os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
                     | getattr(os, "O_CLOEXEC", 0))
            while True:
                try:
                    # O_EXCL: never an existing file, nor a link planted under this name.
                    self._file = os.open(f"{number}.part", flags, 0o600, dir_fd=self._dir)
                    break
                except FileExistsError:
                    number += 1
            self._number = number
        except OSError:
            self._fail("failed")

    def _fail(self, status):
        self._status = status
        self._buffer = []
        if self._file is not None:
            try:
                os.close(self._file)
            except OSError:
                pass
            self._file = None
        # A partial file would read as the whole output.
        if self._dir is not None and self._number is not None:
            self._unlink(f"{self._number}.part")
        self._number = None
        if status == "unsafe":
            self._close_dir()

    def _evict(self):
        try:
            entries = self._entries()
        except OSError:
            return 0
        current = self._number
        kept = []
        for entry in entries:
            number, name, size, finished = entry
            # A `.part` other than this cell's was abandoned: it goes, uncounted.
            if not finished and number != current:
                self._unlink(name)
            else:
                kept.append(entry)
        total = sum(size for _, _, size, _ in kept)
        removed = 0
        for number, name, size, _ in kept:
            if total <= self.task_limit:
                break
            if number == current or not self._unlink(name):
                continue
            total -= size
            removed += 1
        return removed


# Set from the init frame; None: the harness gave no directory.
_kept = None


_output_lock = threading.RLock()


class _Output(io.TextIOBase):
    """stdout/stderr of user code, sent line by line and capped per exec."""

    def __init__(self, stream):
        self.stream = stream
        self.buffer = ""

    def writable(self):
        return True

    def write(self, text):
        if not isinstance(text, str):
            raise TypeError("write() expects a str")
        # Both streams' threads count against the same limit.
        with _output_lock:
            return self._write(text)

    def _write(self, text):
        if _state["exec_id"] is None or not text:
            return len(text)
        if _state["truncated"]:
            return len(text)
        encoded = text.encode("utf-8", "replace")
        remaining = OUTPUT_LIMIT - _state["output_bytes"]
        _state["output_bytes"] += len(encoded)
        if len(encoded) > remaining:
            last = encoded[:remaining].decode("utf-8", "ignore") + "\n[output truncated at 1 MiB]\n"
            # The file holds what the harness receives, which its masking reads.
            if _kept is not None:
                _kept.write(last.encode("utf-8"))
            self.buffer += last
            _state["truncated"] = True
            self.flush()
            return len(text)
        if _kept is not None:
            _kept.write(encoded)
        self.buffer += text
        cut = self.buffer.rfind("\n") + 1
        if len(self.buffer) >= OUTPUT_CHUNK:
            cut = len(self.buffer)
        if cut:
            pending, self.buffer = self.buffer[:cut], self.buffer[cut:]
            self._send(pending)
        return len(text)

    def flush(self):
        with _output_lock:
            pending, self.buffer = self.buffer, ""
            self._send(pending)

    def _send(self, text):
        exec_id = _state["exec_id"]
        if exec_id is None or not text:
            return
        for start in range(0, len(text), OUTPUT_CHUNK):
            send({"type": "output", "exec_id": exec_id, "stream": self.stream,
                  "text": text[start:start + OUTPUT_CHUNK]})


# A cell's output, its children's included, as in a terminal or a notebook: fds 1 and 2
# are pipes, and `sys.stdout` / `sys.stderr` write to them too, so a print and the output
# of a command it then runs keep their order. One thread per pipe hands what it reads to
# that stream's `_Output`. Before, fd 1 was /dev/null and fd 2 the harness's diagnostic
# pipe: `subprocess.run(...)` without capture showed the model nothing, not even an error.
# `_flush_outputs` is a barrier: a marker written behind the pending output comes back
# once all of it is sent. The kernel's own fatal errors still reach the harness's pipe
# (faulthandler, on a copy of the original fd 2).
_SYNC = b"\x00\x1btermorcharness-sync\x00"
_SYNC_WAIT = 5.0
_captured = []  # (fd, text stream) once `_capture_fds` ran
_diagnostic_fd = None  # a copy of the original fd 2: the harness's stderr tail
_sync = threading.Condition()
_sync_counts = {}  # fd -> [markers written, markers seen]
_sync_write = threading.Lock()


def _capture_fds(sinks):
    import faulthandler

    global _diagnostic_fd
    _diagnostic_fd = os.dup(2)
    faulthandler.enable(file=_diagnostic_fd, all_threads=True)
    streams = []
    for fd, sink in ((1, sinks[0]), (2, sinks[1])):
        read, write = os.pipe()
        os.dup2(write, fd)
        os.close(write)
        _sync_counts[fd] = [0, 0]
        threading.Thread(target=_drain, args=(read, fd, sink), daemon=True,
                         name=f"termorcharness-fd{fd}").start()
        stream = open(fd, "w", encoding="utf-8", errors="replace", buffering=1, closefd=False)
        _captured.append((fd, stream))
        streams.append(stream)
    return streams


def _drain(read, fd, sink):
    decode = codecs.getincrementaldecoder("utf-8")(errors="replace")
    carry = b""
    while True:
        try:
            chunk = os.read(read, 65536)
        except OSError:
            return
        if not chunk:
            return
        parts = (carry + chunk).split(_SYNC)
        carry = b""
        last = parts[-1]
        # The start of a marker the next read completes.
        for size in range(min(len(last), len(_SYNC) - 1), 0, -1):
            if _SYNC.startswith(last[-size:]):
                carry, parts[-1] = last[-size:], last[:-size]
                break
        for index, part in enumerate(parts):
            synced = index < len(parts) - 1
            try:
                if part:
                    sink.write(decode.decode(part))
                if synced:
                    sink.flush()
            except Exception:  # never stop reading: a full pipe would block the cell
                pass
            if synced:
                with _sync:
                    _sync_counts[fd][1] += 1
                    _sync.notify_all()
        # What was written is sent at once, as `flush()` sent it before: a partial line
        # reaches the pipe only when the cell flushes it.
        try:
            sink.flush()
        except Exception:
            pass


def _flush_outputs():
    if not _captured:
        return
    targets = []
    with _sync_write:
        for fd, stream in _captured:
            try:
                stream.flush()
            except Exception:
                pass
            os.write(fd, _SYNC)
            _sync_counts[fd][0] += 1
            targets.append((fd, _sync_counts[fd][0]))
    with _sync:
        _sync.wait_for(lambda: all(_sync_counts[fd][1] >= n for fd, n in targets), _SYNC_WAIT)


# The kernel starts in the task worktree; cells may chdir away from it.
_ROOT = os.getcwd()


def _worktree_relative(path):
    """`/app/src/x.py` or `./src/x.py` -> `src/x.py` when it lies in the
    worktree (task instructions often give absolute paths). Anything else is
    sent as given, for the harness to refuse. Always with `/`: the harness
    refuses `\\`, so that a protected path has a single spelling."""
    path = os.fspath(path)
    try:
        relative = os.path.relpath(os.path.normpath(os.path.join(_ROOT, path)), _ROOT)
    except ValueError:  # Another drive on Windows: no relative path exists.
        return path
    if relative == "." or relative == ".." or relative.startswith(".." + os.sep):
        return path
    return relative.replace(os.sep, "/")


def _ends_lines_with_crlf(path):
    """True when the file exists and every one of its line breaks is CRLF.
    `Path.read_text()` turns CRLF into LF: without this, rewriting a CRLF file
    from its text would change every line of it."""
    try:
        with open(path, "rb") as f:
            data = f.read(MAX_FRAME)
    except OSError:
        return False
    crlf = data.count(b"\r\n")
    return crlf > 0 and crlf == data.count(b"\n")


class Host:
    """`termorcharness` in user code: the harness checks and journals calls it receives."""

    def __init__(self):
        self._next = 0
        self._pending = {}
        self._lock = threading.Lock()
        self._job_statuses = {}

    def call(self, method, **params):
        if method == "rlm.job_wait" and threading.current_thread() is not threading.main_thread():
            raise HostError("wait for background commands on the main thread of the cell")
        if method in ("rlm.job_status", "rlm.job_wait") and type(params.get("id")) is str:
            if params.keys() == {"id"}:
                return self._job_status(method, params)
            if method == "rlm.job_wait" and params.keys() == {"id", "timeout"}:
                timeout = params["timeout"]
                if (timeout is None or (type(timeout) is float and math.isfinite(timeout))
                        or (type(timeout) is int and timeout.bit_length() <= 64)):
                    return self._job_status(method, params)
        return self._call(method, params)

    def _job_status(self, method, params):
        job_id = params["id"]
        with self._lock:
            cached = self._job_statuses.get(job_id)
        if cached is not None:
            refreshed, result = cached
            nonblocking = method == "rlm.job_status" or (
                params.get("timeout") is not None and params["timeout"] <= 0
            )
            if result["status"] != "running" or (nonblocking and time.monotonic() - refreshed < 0.25):
                # Yield on repeated reads, including waits on jobs that have already ended.
                time.sleep(0.01)
                return result.copy()

        result = self._call(method, params)
        with self._lock:
            previous = self._job_statuses.pop(job_id, None)
            # A running reply and a completion can be delivered to different cell threads.
            if previous is not None and previous[1]["status"] != "running":
                self._job_statuses[job_id] = previous
            else:
                self._job_statuses[job_id] = (time.monotonic(), result.copy())
            if len(self._job_statuses) > 32:
                del self._job_statuses[next(iter(self._job_statuses))]
        return result

    def _call(self, method, params):
        with self._lock:
            self._next += 1
            call_id = self._next
            slot = {"event": threading.Event(), "reply": None}
            self._pending[call_id] = slot
        _flush_outputs()
        try:
            send({"type": "host_call", "id": call_id, "exec_id": _state["exec_id"],
                  "method": method, "params": params})
            # Short waits keep the main thread interruptible while a card is open.
            while not slot["event"].wait(0.1):
                pass
        finally:
            with self._lock:
                self._pending.pop(call_id, None)
        reply = slot["reply"]
        if not reply.get("ok"):
            raise HostError(reply.get("error") or "refused by the harness")
        return reply.get("result")

    def deliver(self, reply):
        with self._lock:
            slot = self._pending.get(reply.get("id"))
        if slot is not None:
            slot["reply"] = reply
            slot["event"].set()

    def write_file(self, path, text):
        """Write a text file in the task worktree, subject to the harness policy.
        An existing file whose lines all end with CRLF keeps CRLF endings."""
        path = _worktree_relative(path)
        text = str(text)
        if "\r" not in text and _ends_lines_with_crlf(os.path.join(_ROOT, path)):
            text = text.replace("\n", "\r\n")
        return self.call("fs.write", path=path, text=text)

    def info(self):
        return self.call("env.info")

    def grep(self, pattern, path=None, *, include=None, exclude=None, ignore_case=False,
             literal=False, whole_word=False, context=0, before=None, after=None,
             max_results=200):
        """Search the files git sees in the worktree (tracked and untracked, .gitignore
        respected). `pattern` is a Rust regex (`literal=True` for plain text, "" for every line); `include`
        and `exclude` are globs ("*.py", "src/**/*.rs"). Returns a GrepResult: a dict
        that prints grouped by file, like `rg --heading`. Needs the harness flag search.grep."""
        def globs(value):
            if value is None:
                return []
            if isinstance(value, str):
                return [value]
            return [str(item) for item in value]

        params = {
            "pattern": str(pattern), "literal": bool(literal), "ignore_case": bool(ignore_case),
            "whole_word": bool(whole_word), "include": globs(include), "exclude": globs(exclude),
            "before": int(context if before is None else before),
            "after": int(context if after is None else after),
            "max_results": int(max_results),
        }
        # The worktree itself (`/app`, `.`) is the default; a path inside it is sent relative.
        if path is not None and os.path.normpath(os.path.join(_ROOT, os.fspath(path))) != _ROOT:
            params["path"] = _worktree_relative(path)
        return GrepResult(self.call("search.grep", **params))

    def skill(self, name):
        """The skill `name` listed in your instructions: a SkillResult that prints its
        SKILL.md, then its files. `.content` is the SKILL.md, `.path` the skill's folder
        (relative to the working directory, or absolute), `.files` its files within it."""
        return SkillResult(self.call("skill.load", name=str(name)))

    def mcp_tools(self, server=None, schemas=False):
        """MCP servers of the task with their tools: {server: [{name, description,
        inputSchema}, ...]}, or {server: {"error": ...}} for a server out of reach. The
        default McpTools prints short (names, cut descriptions); `schemas=True` returns
        a plain dict, which prints every schema."""
        params = {} if server is None else {"server": str(server)}
        listing = self.call("mcp.tools", **params)
        return listing if schemas else McpTools(listing)

    def mcp_search(self, query, server=None, limit=MCP_SEARCH_LIMIT):
        """The tools whose name or description holds words of `query` (case ignored),
        best first, then by server and name: an McpSearch of at most `limit` (1 to
        MCP_SEARCH_MAX) {server, name, description, inputSchema} matches, printed short.
        Reads the same listing as mcp_tools: it calls no tool and asks no approval."""
        terms = [term for term in str(query).lower().split() if term]
        if not terms:
            raise HostError("termorcharness.mcp_search needs a query")
        if type(limit) is not int or not 1 <= limit <= MCP_SEARCH_MAX:
            raise HostError(f"limit must be an integer from 1 to {MCP_SEARCH_MAX}")
        params = {} if server is None else {"server": str(server)}
        return McpSearch(self.call("mcp.tools", **params), terms, limit)

    def mcp_describe(self, server, tool):
        """The tool `tool` of the MCP server `server`: an McpTool {server, name,
        description, inputSchema}, its inputSchema exactly as the server sent it."""
        server, tool = str(server), str(tool)
        tools = self.call("mcp.tools", server=server).get(server)
        for entry in tools if isinstance(tools, list) else []:
            if isinstance(entry, dict) and entry.get("name") == tool:
                return McpTool(server, entry)
        raise HostError(f"no tool {tool!r} on the MCP server {server!r}: "
                        "termorcharness.mcp_search(query) finds one")

    def mcp(self, server, tool, **arguments):
        """Call `tool` of the MCP server `server` with `arguments`; the harness reaches
        the server, after its policy. Returns an McpResult (`.text`, `.is_error`,
        `["content"]`)."""
        return McpResult(self.call("mcp.call", server=str(server), tool=str(tool),
                                   arguments=arguments))

    def show(self, image, label=None):
        """Show an image to the model: a file path, image bytes (PNG, JPEG, GIF, WebP), a
        matplotlib figure or axes, or a PIL image. It is attached to the result of this cell
        (4 images per cell, 10 per turn at most); with Pillow installed, a larger one is shrunk
        to 1568 px and another format converted. Matplotlib figures still open at the end of a
        cell are shown without asking. Returns what was sent (sha256, size)."""
        data, default_label = _image_source(image)
        data = _fit_image(data)
        if len(data) > MAX_IMAGE_BYTES:
            raise HostError(_without_pillow(
                f"image of {len(data)} bytes, over the {MAX_IMAGE_BYTES} bytes limit: "
                "save it smaller, or as JPEG"))
        params = {"data": base64.b64encode(data).decode("ascii"),
                  "label": str(label or default_label)}
        if isinstance(image, (str, os.PathLike)):
            # Whatever the label says: an image of a secret file taints the task.
            params["path"] = os.fsdecode(image)
        try:
            return ShownImage(self.call("image.show", **params))
        except HostError as error:
            raise HostError(_without_pillow(str(error))) from None

    def __repr__(self):
        return ("<termorcharness host: write_file(path, text), info(), grep(pattern, path=None, ...), "
                "skill(name), mcp_tools(server=None), mcp_search(query), mcp_describe(server, tool), "
                "mcp(server, tool, **arguments), "
                "show(image, label=None), call(method, **params)>")


class SkillResult(dict):
    """Result of termorcharness.skill: `name`, `description`, `path` (the skill's folder),
    `content` (its SKILL.md, `truncated` if cut) and `files` (paths within the folder)."""

    @property
    def content(self):
        return self.get("content") or ""

    @property
    def path(self):
        return self.get("path") or ""

    @property
    def files(self):
        return list(self.get("files") or [])

    def __str__(self):
        out = [self.content.rstrip("\n")]
        if self.get("truncated"):
            out.append("[SKILL.md cut: read the rest from its file]")
        out.append(f"Files of the skill, in {self.path}:")
        out.extend(f"  {name}" for name in self.files)
        return "\n".join(out)

    __repr__ = __str__


# `termorcharness.service`: set on `Host` only when the task has the helper (init `helpers`).
def _service(self, identity, url, method="GET", headers=None, body=None, json=None):
    """Call an https:// service as `identity`, an identity the user declared on this
    machine: the harness adds its credential to the request, and this code never sees
    it. Only the identity's declared hosts are reachable, redirects are not followed,
    and each call waits for a human's approval. `json` sends a JSON body. Returns a
    ServiceResponse (`.status`, `.headers`, `.text`, `.json()`)."""
    headers = {str(k): str(v) for k, v in (headers or {}).items()}
    if json is not None:
        if body is not None:
            raise HostError("give `body` or `json`, not both")
        body = _json_module.dumps(json)
        if not any(k.lower() == "content-type" for k in headers):
            headers["Content-Type"] = "application/json"
    if isinstance(body, (bytes, bytearray)):
        body = bytes(body).decode("utf-8")
    params = {"identity": str(identity), "url": str(url), "http_method": str(method),
              "headers": headers, "body": None if body is None else str(body)}
    return ServiceResponse(self.call("secret.call", **params))


class WebPage(dict):
    """A fetched page with named fields and an untrusted-content notice."""

    @property
    def text(self):
        return self["text"]

    @property
    def status(self):
        return self["status"]

    @property
    def url(self):
        return self["url"]

    @property
    def content_type(self):
        return self["content_type"]

    @property
    def truncated(self):
        return self["truncated"]

    @property
    def note(self):
        return self["note"]

    def __str__(self):
        return f"{self.note}\n{self.text}"

    def __repr__(self):
        return (f"{self.note}\nWebPage(status={self.status}, chars={len(self.text)}, "
                f"truncated={self.truncated})")


class WebSearchResults(list):
    """Search results with a notice about the provenance of their content."""

    def __init__(self, reply):
        super().__init__(reply["results"])
        self.note = reply["note"]

    def __repr__(self):
        return f"{self.note}\n{super().__repr__()}"

    __str__ = __repr__


def _fetch(self, url, max_chars=20000):
    """Fetch a public WebPage. Use .text for its untrusted text."""
    reply = self.call("web.fetch", url=url, max_chars=max_chars)
    return WebPage({"note": reply["note"], **reply})


def _web_search(self, query, max_results=8):
    """Search the public web for titles, URLs and snippets."""
    return WebSearchResults(self.call("web.search", query=query, max_results=max_results))


class ServiceResponse(dict):
    """Answer of termorcharness.service: `status`, `headers` (lower-case names), `text`."""

    @property
    def status(self):
        return self.get("status")

    @property
    def ok(self):
        return 200 <= (self.get("status") or 0) < 300

    @property
    def headers(self):
        return self.get("headers") or {}

    @property
    def text(self):
        return self.get("text") or ""

    def json(self):
        return _json_module.loads(self.text)

    def __str__(self):
        return f'{self.get("identity")} {self.status}\n{self.text}'


def _mcp_quoted(value, limit):
    """Untrusted text of a server (a name, a description) as one quoted field: quotes,
    backslashes, control, format and line-separator characters escaped, so it can
    never end its field or its line; cut to `limit` chars of the escaped form, then
    marked. Only for printing: the data keeps the server's exact text."""
    out, size = [], 0
    for char in str(value or ""):
        if char in '"\\':
            piece = "\\" + char
        elif unicodedata.category(char)[0] == "C" or unicodedata.category(char) in ("Zl", "Zp"):
            code = ord(char)
            piece = f"\\u{code:04x}" if code <= 0xFFFF else f"\\U{code:08x}"
        else:
            piece = char
        if size + len(piece) > limit:
            return '"' + "".join(out) + '\u2026" [cut]'
        out.append(piece)
        size += len(piece)
    return '"' + "".join(out) + '"'


def _mcp_bounded(lines, hidden, what):
    """`lines` printed under MCP_NOTE, at most MCP_PRINT_BYTES of UTF-8 in all: the
    lines past the bound are dropped and counted. `hidden` items were already left out."""
    out, size = [MCP_NOTE], len(MCP_NOTE.encode())
    budget = MCP_PRINT_BYTES - 200  # room for the closing note
    for index, line in enumerate(lines):
        cost = len(line.encode()) + 1
        if size + cost > budget:
            hidden += len(lines) - index
            break
        out.append(line)
        size += cost
    if hidden:
        out.append(f"[{hidden} more {what} not shown: output cut at {MCP_PRINT_BYTES} bytes; "
                   "narrow it with termorcharness.mcp_search(query, server=...)]")
    return "\n".join(out)


def _mcp_entries(listing):
    """(server, tool) pairs of an mcp.tools listing, and {server: error} for those out
    of reach."""
    tools, errors = [], {}
    for server, entry in (listing or {}).items():
        if isinstance(entry, list):
            tools.extend((server, tool) for tool in entry if isinstance(tool, dict))
        else:
            errors[server] = (entry or {}).get("error") if isinstance(entry, dict) else entry
    return tools, errors


def _mcp_error_lines(errors):
    return [f"{_mcp_quoted(server, MCP_NAME_CHARS)}: out of reach, "
            f"{_mcp_quoted(error, MCP_ERROR_CHARS)}" for server, error in errors.items()]


class McpTools(dict):
    """Result of termorcharness.mcp_tools(): the listing as the harness gives it,
    {server: [{name, description, inputSchema}, ...]} or {server: {"error": ...}}.
    Prints short: one line per tool under its server, quoted name and description cut
    to MCP_TOOL_CHARS, MCP_PRINT_BYTES in all; mcp_describe prints a tool's schema."""

    def __str__(self):
        lines, errors = [], {}
        for server, tools in self.items():
            if not isinstance(tools, list):
                errors[server] = tools.get("error") if isinstance(tools, dict) else tools
                continue
            lines.append(f"{_mcp_quoted(server, MCP_NAME_CHARS)}: {len(tools)} tools")
            lines.extend(f"  {_mcp_quoted(tool.get('name'), MCP_NAME_CHARS)}: "
                         f"{_mcp_quoted(tool.get('description'), MCP_TOOL_CHARS)}"
                         for tool in tools if isinstance(tool, dict))
        return _mcp_bounded(lines + _mcp_error_lines(errors), 0, "lines")

    __repr__ = __str__


class McpSearch(list):
    """Result of termorcharness.mcp_search: [{server, name, description, inputSchema}, ...]
    as the servers sent them, best match first; `truncated` when more tools matched
    than `limit`, `unavailable` {server: error} for the servers out of reach. Prints
    one quoted line per match, MCP_PRINT_BYTES in all."""

    def __init__(self, listing, terms, limit):
        tools, self.unavailable = _mcp_entries(listing)
        scored = []
        for server, tool in tools:
            name = str(tool.get("name") or "").lower()
            text = str(tool.get("description") or "").lower()
            score = sum(2 if term in name else 1 if term in text else 0 for term in terms)
            if score:
                scored.append((-score, server, name, tool))
        scored.sort(key=lambda item: item[:3])
        self.truncated = len(scored) > limit
        super().__init__({"server": server, **tool} for _, server, _, tool in scored[:limit])

    def __str__(self):
        lines = [f"{_mcp_quoted(t['server'], MCP_NAME_CHARS)} / "
                 f"{_mcp_quoted(t.get('name'), MCP_NAME_CHARS)}: "
                 f"{_mcp_quoted(t.get('description'), MCP_SEARCH_CHARS)}" for t in self]
        if not self:
            lines.append("no tool matches: try other words, or termorcharness.mcp_tools()")
        if self.truncated:
            lines.append(f"[more tools match: narrow the query or raise limit, up to {MCP_SEARCH_MAX}]")
        return _mcp_bounded(lines + _mcp_error_lines(self.unavailable), 0, "lines")

    __repr__ = __str__


class McpTool(dict):
    """Result of termorcharness.mcp_describe: `server`, `name`, `description` and
    `inputSchema`, as the server sent them. Prints the quoted name, the description
    cut to MCP_DESCRIBE_CHARS and the schema as ASCII JSON on one line."""

    def __init__(self, server, tool):
        super().__init__(server=server, name=tool.get("name"),
                         description=tool.get("description"),
                         inputSchema=tool.get("inputSchema"))

    def __str__(self):
        return (f"{MCP_NOTE}\n{_mcp_quoted(self['server'], MCP_NAME_CHARS)} / "
                f"{_mcp_quoted(self['name'], MCP_NAME_CHARS)}: "
                f"{_mcp_quoted(self['description'], MCP_DESCRIBE_CHARS)}\n"
                f"inputSchema: {json.dumps(self['inputSchema'])}")

    __repr__ = __str__


class McpResult(dict):
    """Result of termorcharness.mcp, as the server sent it: `content` (text, image, resource
    parts), `isError`, and `structuredContent` when the tool returns one. Prints
    its text parts; binary parts are only named, their base64 stays in `content`."""

    @property
    def text(self):
        return "\n".join(part.get("text", "") for part in self.get("content") or []
                         if part.get("type") == "text")

    @property
    def is_error(self):
        return bool(self.get("isError"))

    def __str__(self):
        out = [self.text] if self.text else []
        shown = {item.get("part"): item for item in self.get("termorcharnessImages") or []}
        for index, part in enumerate(self.get("content") or []):
            if part.get("type") != "text":
                size = len(part.get("data") or "")
                line = f'[{part.get("type")} {part.get("mimeType", "")} {size} base64 chars'
                status = shown.get(index)
                if status is not None and status.get("sent"):
                    line += ", shown to the model"
                elif status is not None:
                    line += f', not shown to the model: {status.get("reason")}'
                out.append(line + "]")
        if self.is_error:
            out.insert(0, "[MCP tool error]")
        return "\n".join(out)

    __repr__ = __str__


class GrepResult(dict):
    """Result of termorcharness.grep: `matches` (files with their lines), `files`, `lines`,
    `limitHit`, `truncated` and `stats`. Prints like `rg --heading`: the path once,
    then `line:text` for a match, `line-text` for context and `--` between groups.
    The path is not repeated on every line: the output reaches the model, so it
    is kept short."""

    @property
    def matches(self):
        return self.get("matches", [])

    def __str__(self):
        out = []
        for hit in self.matches:
            if out:
                out.append("")
            out.append(hit["path"])
            previous = None
            for line in hit["lines"]:
                if previous is not None and line["number"] != previous + 1:
                    out.append("--")
                sep = ":" if line["matched"] else "-"
                out.append(f'{line["number"]}{sep}{line["text"]}')
                previous = line["number"]
        stats = self.get("stats", {})
        summary = f'{self.get("lines", 0)} matching line(s) in {self.get("files", 0)} file(s)'
        if self.get("limitHit"):
            summary += ", max_results reached: narrow the search"
        if self.get("truncated"):
            summary += ", output truncated"
        out.append(f'[{summary}; {stats.get("engine")} in {stats.get("elapsedMs")} ms]')
        return "\n".join(out)

    __repr__ = __str__


class ShownImage(dict):
    """An image termorcharness.show attached to the result of the cell: `sha256`, `mimeType`,
    `width`, `height`, `bytes`, `label`."""

    def __repr__(self):
        return (f'<image shown to the model: {self.get("label")}, {self.get("width")}x'
                f'{self.get("height")} {self.get("mimeType")}, sha256 {str(self.get("sha256"))[:12]}>')

    __str__ = __repr__


_IMAGE_MAGIC = ((b"\x89PNG\r\n\x1a\n", "image/png"), (b"\xff\xd8\xff", "image/jpeg"),
                (b"GIF87a", "image/gif"), (b"GIF89a", "image/gif"))


def _image_mime(data):
    for magic, mime in _IMAGE_MAGIC:
        if data.startswith(magic):
            return mime
    if data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        return "image/webp"
    return None


def _pillow():
    """PIL.Image, or None: Pillow is not part of every Python."""
    try:
        from PIL import Image
    except Exception:
        return None
    return Image


def _without_pillow(reason):
    if _pillow() is None and ("limit" in reason or "convert it" in reason):
        return reason + " (Pillow is not installed in this kernel: termorcharness.show cannot shrink or convert it)"
    return reason


def _figure_png(figure):
    """PNG of a matplotlib figure, at its own dpi unless that is over MAX_IMAGE_EDGE."""
    width, height = figure.get_size_inches()
    dpi = min(float(figure.dpi), int(MAX_IMAGE_EDGE / max(width, height, 0.01)))
    buffer = io.BytesIO()
    figure.savefig(buffer, format="png", dpi=dpi)
    return buffer.getvalue()


def _encoded(image, form, **options):
    buffer = io.BytesIO()
    image.save(buffer, format=form, **options)
    return buffer.getvalue()


def _image_source(image):
    """(bytes, label) of what termorcharness.show was given."""
    if isinstance(image, (bytes, bytearray, memoryview)):
        return bytes(image), "image"
    if isinstance(image, (str, os.PathLike)):
        path = os.fspath(image)
        with open(path, "rb") as f:
            data = f.read(IMAGE_FILE_LIMIT + 1)
        if len(data) > IMAGE_FILE_LIMIT:
            raise HostError(f"{path} is over {IMAGE_FILE_LIMIT // (1024 * 1024)} MiB: save a smaller image")
        return data, path
    figure = image if hasattr(image, "savefig") else getattr(image, "figure", None)
    if hasattr(figure, "savefig") and hasattr(figure, "get_size_inches"):
        number = getattr(figure, "number", None)
        return _figure_png(figure), f"figure {number}" if number is not None else "figure"
    if all(hasattr(image, name) for name in ("save", "size", "mode", "convert")):
        if image.mode not in ("1", "L", "LA", "P", "RGB", "RGBA"):
            image = image.convert("RGBA")
        return _encoded(image, "PNG"), "image"
    render = getattr(image, "_repr_png_", None)
    data = render() if callable(render) else None
    if isinstance(data, tuple):
        data = data[0]
    if isinstance(data, str):
        data = base64.b64decode(data)
    if data:
        return bytes(data), type(image).__name__
    raise TypeError("termorcharness.show expects a file path, image bytes, a matplotlib figure or axes, "
                    "or a PIL image")


def _fit_image(data):
    """With Pillow, shrinks an image over the limits and converts a format the model cannot
    read to PNG, then JPEG if PNG is still too heavy. Without it, the image goes as it is
    and the harness says what is wrong with it."""
    Image = _pillow()
    if Image is None:
        return data
    try:
        with Image.open(io.BytesIO(data)) as opened:
            if max(opened.size) <= MAX_IMAGE_EDGE and len(data) <= MAX_IMAGE_BYTES and _image_mime(data):
                return data
            opened.load()
            image = opened.copy()
    except Exception:
        return data
    image.thumbnail((MAX_IMAGE_EDGE, MAX_IMAGE_EDGE))
    if image.mode not in ("L", "LA", "RGB", "RGBA"):
        image = image.convert("RGBA")
    out = _encoded(image, "PNG", optimize=True)
    while len(out) > MAX_IMAGE_BYTES and min(image.size) > 16:
        out = _encoded(image.convert("RGB"), "JPEG", quality=85)
        image = image.resize((max(1, image.width * 7 // 10), max(1, image.height * 7 // 10)))
    return out


_images = {"host": None}


def _show_figures():
    """As in a notebook, the matplotlib figures a cell leaves open (or passes to plt.show())
    are shown to the model, then closed. A refusal is printed, never raised."""
    pyplot = sys.modules.get("matplotlib.pyplot")
    host = _images["host"]
    if pyplot is None or host is None:
        return
    try:
        numbers = list(pyplot.get_fignums())
    except Exception:
        return
    for number in numbers:
        try:
            host.show(pyplot.figure(number))
        except Exception as error:
            print(f"[figure {number} not shown to the model: {error}]", file=sys.stderr)
    try:
        pyplot.close("all")
    except Exception:
        pass


def _pyplot_show(*args, **kwargs):
    _show_figures()


class _PyplotShow:
    """Sets `matplotlib.pyplot.show` to `_show_figures` as pyplot is first imported: the
    kernel has no screen, and a figure shown then closed must still reach the model."""

    def find_spec(self, name, path=None, target=None):
        if name != "matplotlib.pyplot":
            return None
        spec = importlib.machinery.PathFinder.find_spec(name, path)
        exec_module = getattr(getattr(spec, "loader", None), "exec_module", None)
        if exec_module is None:
            return spec

        def load(module):
            exec_module(module)
            module.show = _pyplot_show

        spec.loader.exec_module = load
        return spec


def _seed_font_cache():
    """matplotlib's font cache of the environment, copied into this kernel's own
    MPLCONFIGDIR unless one is there already (the task's own, made or copied before).

    The kernel does it, never the host: the folder is this kernel's, a cell can
    replace it with a link, and only the sandbox bounds where a copy then lands.
    A copy that fails leaves matplotlib to build its cache, as before."""
    source = os.environ.pop("TERMORCHARNESS_FONT_CACHE", None)
    config = os.environ.get("MPLCONFIGDIR")
    if not source or not config:
        return
    target = os.path.join(config, os.path.basename(source))
    partial = f"{target}.{os.getpid()}.part"
    try:
        if os.path.lexists(target):
            return
        with open(source, "rb") as cache:
            data = cache.read()
        os.makedirs(config, exist_ok=True)
        # Whole or not at all: matplotlib never reads half a cache. Owner-writable:
        # it writes the file again when a font it names is gone.
        fd = os.open(partial, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as out:
            out.write(data)
        os.replace(partial, target)
    except OSError:
        try:
            os.unlink(partial)
        except OSError:
            pass


def _prepare_images(host):
    """termorcharness.show for the figures a cell leaves open; no screen for matplotlib."""
    _images["host"] = host
    os.environ.setdefault("MPLBACKEND", "Agg")
    sys.meta_path.insert(0, _PyplotShow())


def _say(self, text, *, final=False):
    self.call("chat.say", text=text, final=final)


class JobHandle:
    """A background command of the task: it runs with the kernel's rights, in the worktree."""

    def __init__(self, host, job_id):
        self._host = host
        self.id = job_id

    def status(self):
        return self._host.call("rlm.job_status", id=self.id)

    @property
    def running(self):
        return self.status()["status"] == "running"

    def tail(self, lines=50):
        return self._host.call("rlm.job_tail", id=self.id, lines=lines)

    def output(self):
        """The last 200 lines retained (16 KiB at most), as text."""
        return self.tail(200)["text"]

    def wait(self, timeout=None):
        """Return the command's final status, or its current status after `timeout` seconds.

        With `timeout=None`, wait until the command ends, subject to its own limit.
        The cell's wall time limit pauses while waiting. An interrupt still ends the wait."""
        if timeout is not None:
            timeout = float(timeout)
            if not math.isfinite(timeout):
                raise ValueError("wait timeout must be finite seconds or None")
        return self._host.call("rlm.job_wait", id=self.id, timeout=timeout)

    def cancel(self):
        return self._host.call("rlm.job_cancel", id=self.id)

    def __repr__(self):
        return f"JobHandle({self.id!r})"


def _start_job(self, argv, *, timeout=600):
    if not isinstance(argv, (list, tuple)):
        raise TypeError("argv must be a list or tuple of arguments")
    result = self.call("rlm.job_start", argv=list(argv), timeout=timeout)
    return JobHandle(self, result["id"])


def _run_command(self, command, *, timeout=600):
    """Starts `command` in the background and returns its handle at once.

    `command` is a shell command line (run by /bin/sh) or a list of arguments; `timeout=None`
    is the longest limit the harness allows (24 h)."""
    if timeout is None:
        timeout = 86400
    if isinstance(command, str):
        result = self.call("rlm.job_start", command=command, timeout=timeout)
    elif isinstance(command, (list, tuple)):
        result = self.call("rlm.job_start", argv=list(command), timeout=timeout)
    else:
        raise TypeError("command must be a string or a list of arguments")
    return JobHandle(self, result["id"])


def _job(self, job_id):
    return JobHandle(self, job_id)


def _run_job(encoded):
    env = dict(os.environ, TERMORCHARNESS_JOB_SCRATCH=os.environ["HOME"])
    proc = subprocess.Popen(json.loads(encoded), env=env, stdin=subprocess.DEVNULL,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    decode = codecs.getincrementaldecoder("utf-8")(errors="replace")
    with proc.stdout:
        while chunk := proc.stdout.read1(8192):
            sys.stdout.write(decode.decode(chunk))
            sys.stdout.flush()
        sys.stdout.write(decode.decode(b"", final=True))
    return proc.wait()


class Goal:
    """The task's goal: `get()`, `complete(summary)` to claim it done, `block(reason)`."""

    def __init__(self, host):
        self._host = host

    def get(self):
        return self._host.call("goal.get")

    def complete(self, summary):
        return self._host.call("goal.complete", summary=summary)

    def block(self, reason):
        return self._host.call("goal.block", reason=reason)

    def __repr__(self):
        return "termorcharness.goal"


def _send_result(result):
    """The cell's result frame."""
    data = json.dumps(result, ensure_ascii=False).encode("utf-8")
    if len(data) > MAX_FRAME:
        raise ProtocolError(f"trame sortante de {len(data)} octets")
    _outbox.put(struct.pack(">I", len(data)) + data)


def _short_repr(value):
    try:
        text = repr(value)
    except Exception as error:  # a broken __repr__ must not lose the result
        text = f"<repr impossible : {type(error).__name__}>"
    if len(text) > REPR_LIMIT:
        text = text[:REPR_LIMIT] + f"… [{len(text) - REPR_LIMIT} caractères omis]"
    return text


def _format_error(error):
    tb = error.__traceback__
    while tb is not None and tb.tb_frame.f_code.co_filename != CELL:
        tb = tb.tb_next
    return "".join(traceback.format_exception(type(error), error, tb)).rstrip()


def _execute(code, namespace):
    tree = ast.parse(code, CELL, "exec")
    last = None
    if tree.body and isinstance(tree.body[-1], ast.Expr):
        last = ast.Expression(tree.body.pop().value)
    exec(compile(tree, CELL, "exec"), namespace)
    if last is None:
        return None
    value = eval(compile(last, CELL, "eval"), namespace)
    if value is None:
        return None
    namespace["_"] = value
    return _short_repr(value)


def _execute_cell(code, namespace):
    """The cell, then the figures it left open, even when it failed; not when interrupted."""
    try:
        value = _execute(code, namespace)
    except KeyboardInterrupt:
        raise
    except BaseException:
        _show_figures()
        raise
    _show_figures()
    return value


def _run(message, namespace):
    exec_id = message["id"]
    started = time.monotonic()
    status, value, error, kept = "ok", None, None, None
    try:
        if _kept is not None:
            _kept.start()
        with _state_lock:
            _state.update(exec_id=exec_id, interrupt=None, output_bytes=0, truncated=False)
        try:
            value = _execute_cell(message.get("code", ""), namespace)
        finally:
            with _state_lock:
                # The cell's code is over: a pending interrupt is no longer sent nor raised.
                _state["interrupt"] = "closed"
            _flush_outputs()
            if _kept is not None:
                kept = _kept.finish()
    except KeyboardInterrupt:
        # Also covers an interrupt that lands just after the cell finished.
        status, error = "interrupted", "Interrupted by the harness."
    except BaseException as exc:  # SystemExit included: the kernel stays alive
        status, error = "error", _format_error(exc)
    finally:
        with _state_lock:
            _state.update(exec_id=None, interrupt=None)
    result = {"type": "result", "exec_id": exec_id, "status": status, "value": value,
              "error": error, "duration_ms": int((time.monotonic() - started) * 1000)}
    if kept is not None:
        result["kept_output"] = kept
    return result


# The namespace kept across a restart of the harness (`src/state.rs`). The kernel pickles
# and loads; the harness keeps the file out of every sandbox, checks its hash and composes
# every sentence. Names the kernel itself provides are never saved.
STATE_KEEP_OUT = frozenset(("termorcharness", "HostError"))
# Names listed in an answer; what a frame carries stays far under MAX_FRAME.
STATE_NAMES = 500
_NO_FOLLOW = getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_BINARY", 0)
# The snapshot file: this line, then records `kind (m: module, v: value), name length
# (u16), name, blob length (u64), blob`, little-endian. No pickle frames the records.
STATE_MAGIC = b"termorcharness-kernel-state 2\n"
STATE_CHUNK = 1024 * 1024


class _TooLarge(Exception):
    pass


class _CappedFile:
    """The snapshot file, refused past `limit` bytes at every write: a value is
    pickled straight to disk, never held whole in memory."""

    def __init__(self, file, limit):
        self.file = file
        self.limit = limit
        self.used = 0
        # The disk refused a write (a full disk): the snapshot fails, not the value.
        self.failed = False

    def write(self, chunk):
        # Protocol 5 hands an array's buffer over as a `PickleBuffer`, which has no len().
        size = memoryview(chunk).nbytes
        if self.used + size > self.limit:
            raise _TooLarge
        try:
            self.file.write(chunk)
        except OSError:
            self.failed = True
            raise
        self.used += size
        return size

    def left(self):
        return self.limit - self.used


def _state_name(name):
    return (isinstance(name, str) and name.isidentifier() and not name.startswith("_")
            and name not in STATE_KEEP_OUT)


def _defined_in_cell(value):
    # pickle saves a function or a class by reference: one a cell defined is not
    # found again in the kernel's module. The kernel's own classes are.
    return (isinstance(value, (types.FunctionType, type))
            and getattr(value, "__module__", None) == "__main__"
            and globals().get(getattr(value, "__qualname__", "")) is not value)


# Libraries whose reducers copy an object whole in memory before pickle writes a byte:
# one of their objects whose size is not cheap to know is not pickled at all.
COPYING_REDUCERS = ("torch", "tensorflow", "jax", "jaxlib")
# A container's items looked at for a size, one level deep, up to this many.
SIZED_ITEMS = 10000
# The namespace of the last snapshot that went past the harness's time: not tried again
# until a name is bound to another object.
_slow_snapshot = None


def _own_size(value):
    """What a value plainly takes when it is cheap to know (bytes, strings, arrays,
    DataFrames); None for an object of a copying library whose size is not; else 0."""
    try:
        if isinstance(value, (bytes, bytearray, str)):
            return len(value)
        # torch saves a tensor's whole storage: a view of one row carries the full matrix.
        # torch is looked up, never imported.
        torch = sys.modules.get("torch")
        if torch is not None and isinstance(value, torch.Tensor):
            try:
                return int(value.untyped_storage().nbytes())
            except Exception:
                return None
        nbytes = getattr(value, "nbytes", None)
        if isinstance(nbytes, int):
            return nbytes
        module = type(value).__module__ or ""
        if module.startswith("pandas") and hasattr(value, "memory_usage"):
            usage = value.memory_usage(index=True, deep=False)
            return int(usage.sum() if hasattr(usage, "sum") else usage)
        # A subclass defined elsewhere (transformers' BertModel is a torch.nn.Module) keeps
        # its base's reducer.
        if any((getattr(cls, "__module__", None) or "").split(".")[0] in COPYING_REDUCERS
               for cls in type(value).__mro__):
            return None
    except Exception:
        pass
    return 0


def _size_hint(value):
    """`_own_size`, or for a dict, list or tuple the sum of its items' (a `state_dict`
    of tensors): None when one of them cannot be bounded."""
    size = _own_size(value)
    if size != 0 or not isinstance(value, (dict, list, tuple)) or len(value) > SIZED_ITEMS:
        return size
    total = 0
    for item in (value.values() if isinstance(value, dict) else value):
        part = _own_size(item)
        if part is None:
            return None
        total += part
    return total


def _snapshot(message, namespace):
    global _slow_snapshot
    names = [(name, value) for name, value in list(namespace.items()) if _state_name(name)]
    key = tuple((name, id(value)) for name, value in names)
    if key == _slow_snapshot:
        return {"failed": True, "slow": True}
    started = time.monotonic()
    _slow_snapshot = key
    try:
        path = message["path"]
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass
        fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_EXCL | _NO_FOLLOW, 0o600)
        saved, skipped = [], []
        with os.fdopen(fd, "w+b") as file:
            out = _CappedFile(file, int(message["limit"]))
            out.write(STATE_MAGIC)
            for name, value in names:
                module = isinstance(value, types.ModuleType)
                if not module and _defined_in_cell(value):
                    skipped.append({"name": name, "reason": "defined_in_cell"})
                    continue
                size = None if module else _size_hint(value)
                if not module and size is None:
                    skipped.append({"name": name, "reason": "size_unknown"})
                    continue
                if not module and size > out.left():
                    skipped.append({"name": name, "reason": "too_large"})
                    continue
                encoded = name.encode("utf-8")
                start = out.used
                try:
                    out.write((b"m" if module else b"v") + len(encoded).to_bytes(2, "little")
                              + encoded + bytes(8))
                    if module:
                        out.write(value.__name__.encode("utf-8"))
                    else:
                        pickle.dump(value, out, protocol=pickle.HIGHEST_PROTOCOL)
                except Exception as error:
                    # A full disk fails the whole snapshot: the harness keeps the previous
                    # one rather than a file that lost this value under a false reason.
                    if out.failed:
                        raise
                    # Back to where the record began: the file holds whole records only.
                    file.seek(start)
                    file.truncate()
                    out.used = start
                    reason = "too_large" if isinstance(error, _TooLarge) else "unpicklable"
                    skipped.append({"name": name, "reason": reason})
                    continue
                end = out.used
                blob = start + 3 + len(encoded) + 8
                file.seek(blob - 8)
                file.write((end - blob).to_bytes(8, "little"))
                file.seek(end)
                saved.append(name)
            file.flush()
            file.seek(0)
            digest = hashlib.sha256()
            while chunk := file.read(STATE_CHUNK):
                digest.update(chunk)
    except Exception:
        # A failure (no file, a full disk) says nothing of the time: tried again next
        # time. Only an interrupt keeps the key.
        _slow_snapshot = None
        raise
    # Within the harness's time: tried again at the next one whatever happens. An
    # interrupt or a slow snapshot leaves the key set.
    budget = message.get("budget_ms")
    if budget is None or time.monotonic() - started <= int(budget) / 1000:
        _slow_snapshot = None
    return {"saved": sorted(saved)[:STATE_NAMES], "skipped": skipped[:STATE_NAMES],
            "bytes": out.used, "sha256": digest.hexdigest()}


def _records(data):
    """The records of a snapshot, all checked before anything loads: a damaged
    frame refuses the whole file."""
    if not data.startswith(STATE_MAGIC):
        raise ValueError("not a snapshot")
    view, at, records = memoryview(data), len(STATE_MAGIC), []
    while at < len(view):
        if at + 3 > len(view) or view[at] not in b"mv":
            raise ValueError("damaged record")
        kind, size = view[at], int.from_bytes(view[at + 1:at + 3], "little")
        at += 3
        if at + size + 8 > len(view):
            raise ValueError("damaged record")
        name = bytes(view[at:at + size]).decode("utf-8")
        at += size
        size = int.from_bytes(view[at:at + 8], "little")
        at += 8
        if at + size > len(view):
            raise ValueError("damaged record")
        records.append((kind == ord("m"), name, view[at:at + size]))
        at += size
    return records


def _restore(message, namespace):
    limit = int(message["limit"])
    path = message["path"]
    # Read once, then hashed and loaded from memory: what is checked is what is loaded.
    fd = os.open(path, os.O_RDONLY | _NO_FOLLOW)
    with os.fdopen(fd, "rb") as file:
        data = file.read(limit + 1)
    try:
        os.unlink(path)
    except OSError:
        pass
    if len(data) > limit or hashlib.sha256(data).hexdigest() != message["sha256"]:
        return {"refused": True}
    restored, failed = [], []
    for module, name, blob in _records(data):
        if not _state_name(name):
            continue
        try:
            if module:
                namespace[name] = importlib.import_module(str(blob, "utf-8"))
            else:
                namespace[name] = pickle.loads(blob)
            restored.append(name)
        except Exception:
            failed.append({"name": name, "reason": "load_failed"})
    return {"restored": sorted(restored)[:STATE_NAMES], "failed": failed[:STATE_NAMES]}


def _state_operation(message, namespace):
    """A snapshot or a restore, between cells; interruptible as a cell is, silent."""
    snapshot = message["type"] == "snapshot"
    reply = {"type": "saved" if snapshot else "restored", "id": message["id"]}
    try:
        with _state_lock:
            # `truncated`: what a `__reduce__` prints goes nowhere.
            _state.update(exec_id=message["id"], interrupt=None, output_bytes=0, truncated=True)
        try:
            reply.update((_snapshot if snapshot else _restore)(message, namespace))
        finally:
            with _state_lock:
                _state["interrupt"] = "closed"
    except BaseException:  # an interrupt included: nothing the harness would keep
        reply.update({"failed": True} if snapshot else {"refused": True})
    finally:
        with _state_lock:
            _state.update(exec_id=None, interrupt=None, truncated=False)
    send(reply)


# An interrupt is a real SIGINT: `_thread.interrupt_main` only sets a flag, which a cell blocked
# in `time.sleep` or `subprocess` reads when that call returns, however long it takes. One
# signal is not enough either: CPython checks for signals before a blocking call releases the
# GIL, not between that release and the system call. A SIGINT that reaches the main thread in
# that window runs the C handler, and the call then blocks to its end (measured on Linux, where
# the thread woken by the GIL's release often preempts the main thread right there). So the
# signal is sent again until `_on_sigint` has run, which proves the cell has its
# KeyboardInterrupt; a repeat that arrives after that is ignored. `_state["interrupt"]`:
# None, "requested" (sending), "delivered" (raised), "closed" (the cell's code is over).
INTERRUPT_RESEND = 0.01


def _on_sigint(signum, frame):
    interrupt = _state["interrupt"]
    if interrupt == "requested":
        _state["interrupt"] = "delivered"
        # For the harness, if it must kill the kernel: the interrupt was raised, so the cell
        # caught or lost it (src/exec.rs, `interrupt_mark`). Without this line it never ran.
        if _diagnostic_fd is not None:
            try:
                os.write(_diagnostic_fd, f"[termorcharness kernel] KeyboardInterrupt raised in cell "
                                         f"{_state['exec_id']}\n".encode())
            except OSError:
                pass
        raise KeyboardInterrupt
    if interrupt is None and _state["exec_id"] is not None:
        # Not the harness's signal: a cell that raises SIGINT itself still gets its exception.
        raise KeyboardInterrupt
    # A repeat of a signal already acted upon, or a SIGINT between cells: nothing to interrupt.


def _signal_main():
    if hasattr(signal, "pthread_kill"):
        signal.pthread_kill(threading.main_thread().ident, signal.SIGINT)
    else:
        # Windows: the handler sets the event that those calls wait on, from any thread.
        signal.raise_signal(signal.SIGINT)


_interrupt_wanted = threading.Condition(_state_lock)


def _request_interrupt(exec_id):
    """Called by the reader thread when the harness interrupts `exec_id`."""
    with _state_lock:
        if _state["exec_id"] != exec_id or _state["interrupt"] in ("requested", "closed"):
            return
        handler = signal.getsignal(signal.SIGINT)
        if handler is _on_sigint:
            _state["interrupt"] = "requested"
            _interrupt_wanted.notify()
        elif callable(handler):
            # The cell installed its own handler: one signal, as it would get from a terminal.
            _signal_main()
        else:
            # Raising it under SIG_DFL would end the kernel; under SIG_IGN this does nothing.
            _thread.interrupt_main()


def _interrupter():
    with _state_lock:
        while True:
            if _state["interrupt"] != "requested":
                _interrupt_wanted.wait()
            elif signal.getsignal(signal.SIGINT) is not _on_sigint:
                # The cell took SIGINT over meanwhile: the next request takes the path above.
                _state["interrupt"] = None
            else:
                _signal_main()
                _interrupt_wanted.wait(INTERRUPT_RESEND)


def main():
    init = read_frame()
    if not init or init.get("type") != "init" or init.get("protocol") != PROTOCOL:
        os._exit(2)
    # A background launcher may ignore SIGINT; CPython preserves SIG_IGN across
    # exec. The kernel owns its interrupt protocol, independently of that
    # terminal disposition. Set this once: a cell may still change its handler
    # and the harness will kill it if it ignores the interrupt grace period.
    # The signal mask is inherited the same way: started by a thread that blocks SIGINT,
    # the kernel kept every interrupt pending and the cell ran to its limit (measured under
    # the desktop app's daemon). No signal starts blocked here, nor in what a cell starts.
    if hasattr(signal, "pthread_sigmask"):
        signal.pthread_sigmask(signal.SIG_SETMASK, set())
    signal.signal(signal.SIGINT, _on_sigint)
    _seed_font_cache()
    os.chdir(init["worktree"])
    # Like `python3` started in the worktree (or a notebook there): its modules
    # import. Added after the kernel's own imports, so a module of the
    # repository never replaces one the kernel uses.
    sys.path.insert(0, init["worktree"])
    # `-I` ignores PYTHONPATH; a container image may rely on it (FreeCAD's Mod
    # directories). Applied as `python3` would, after the worktree. Outside a
    # container the environment is cleared, so there is none.
    extra = [entry for entry in os.environ.get("PYTHONPATH", "").split(os.pathsep) if entry]
    sys.path[1:1] = [entry for entry in extra if entry not in sys.path]
    global _kept
    helpers = init.get("helpers") or ()
    if init.get("outputs"):
        _kept = _KeptOutput(init["outputs"], init["worktree"])
        _kept.sweep()
    if "service" in helpers:
        Host.service = _service
    if "web" in helpers:
        Host.fetch = _fetch
        Host.web_search = _web_search
    host = Host()
    if "say" in helpers:
        Host.say = _say
    if "rlm_jobs" in helpers:
        Host.run = _run_command
        Host.start_job = _start_job
        Host.job = _job
    if "goal" in helpers:
        host.goal = Goal(host)
    _prepare_images(host)
    namespace = {"__name__": "__main__", "termorcharness": host, "HostError": HostError}
    if "job_runner" in helpers:
        namespace["_termorcharness_run_job"] = _run_job
    sys.stdout, sys.stderr = _capture_fds((_Output("stdout"), _Output("stderr")))
    execs = queue.Queue()

    def reader():
        try:
            while True:
                message = read_frame()
                if message is None:
                    break
                kind = message.get("type")
                if kind in ("exec", "snapshot", "restore"):
                    execs.put(message)
                elif kind == "interrupt":
                    _request_interrupt(message.get("id"))
                elif kind == "host_reply":
                    host.deliver(message)
                elif kind == "keep_output" and _kept is not None:
                    _kept.settle(message.get("number"), message.get("keep") is True)
                elif kind == "shutdown":
                    break
        except BaseException:
            pass
        finally:
            # The harness closed fd 3 (it may have been killed) or asked to stop:
            # never outlive it, nor let anything a cell started outlive it. The
            # kernel leads its process group (setpgid in the harness), so this
            # also ends the kernel itself.
            try:
                os.killpg(os.getpgrp(), signal.SIGKILL)
            finally:
                os._exit(0)

    threading.Thread(target=_writer, name="termorcharness-writer", daemon=True).start()
    threading.Thread(target=_interrupter, name="termorcharness-interrupter", daemon=True).start()
    threading.Thread(target=reader, name="termorcharness-reader", daemon=True).start()
    send({"type": "ready", "protocol": PROTOCOL, "python": sys.version.split()[0],
          "pid": os.getpid()})
    while True:
        try:
            message = execs.get()
        except KeyboardInterrupt:
            continue
        if message.get("type") == "exec":
            _send_result(_run(message, namespace))
        else:
            _state_operation(message, namespace)


if __name__ == "__main__":
    main()
