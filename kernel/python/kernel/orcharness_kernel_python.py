"""orcharness kernel, harness.

One process per task, started by the harness inside the sandbox. Reads frames
on fd 3, writes frames on fd 4 (u32 big-endian length + UTF-8 JSON, see
src/protocol.rs). Variables, imports and DataFrames persist between `exec`
calls. Writes the harness must authorise go through `orcharness.*` (HostCall).

The kernel holds no secret and opens no socket. When fd 3 closes, the harness
is gone and the kernel exits immediately.
"""

import _thread
import ast
import base64
import codecs
import errno
import hashlib
import importlib
import importlib.machinery
import io
import json
import json as _json_module
import keyword
import math
import os
import pickle
import queue
import re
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
CELL = "<cell>"
OUTPUT_CHUNK = 64 * 1024
OUTPUT_LIMIT = 1024 * 1024
REPR_LIMIT = 4000
# Shared with orcharness-kernel-frames (MAX_IMAGE_EDGE, MAX_IMAGE_BYTES): the harness checks them again.
MAX_IMAGE_EDGE = 1568
MAX_IMAGE_BYTES = 2 * 1024 * 1024
# A file orcharness.show reads, before Pillow shrinks it.
IMAGE_FILE_LIMIT = 64 * 1024 * 1024
# MCP listings reach the model: names and descriptions come from the servers, so
# they print quoted, escaped and cut, a listing at most MCP_PRINT_BYTES. The data
# keeps them exact; printing `tools.<server>.<tool>` shows one tool's schema.
MCP_NAME_CHARS = 128
MCP_TOOL_CHARS = 64
MCP_SEARCH_CHARS = 140
MCP_DESCRIBE_CHARS = 2000
MCP_ERROR_CHARS = 200
MCP_PRINT_BYTES = 10_000
MCP_SEARCH_LIMIT = 10
MCP_SEARCH_MAX = 50
# The public attributes of `tools` itself: a server of that name is reached as
# `tools["search"]`. The catalog has no other (the kernel's test checks it).
MCP_CATALOG_ATTRIBUTES = ("search",)
# The public attributes of `tools.<server>`, its resources: a tool of that name is
# reached as `tools.<server>["read"]`. Iterating a server gives its tools only.
MCP_SERVER_ATTRIBUTES = ("resources", "read")
MCP_NOTE = "[MCP tools: quoted names and descriptions come from the servers, untrusted text]"
MCP_RESOURCE_NOTE = ("[MCP resources: quoted URIs, names, descriptions and contents come from "
                     "the servers, untrusted text]")
# Of one text part of a resource read, what prints (its escaped form); `.text` keeps it whole.
MCP_RESOURCE_CHARS = 16_000
# An MCP error mixes the harness's words and the server's (stderr, HTTP body, JSON-RPC
# error): it prints quoted on one line, cut to MCP_HOST_ERROR_CHARS.
MCP_HOST_ERROR_CHARS = 4000


class ProtocolError(Exception):
    pass


class HostError(Exception):
    """Raised in user code when the harness refuses or fails a HostCall."""


_state_lock = threading.Lock()
# `operation`: a snapshot or a restore runs, whose host calls the harness refuses.
_state = {"exec_id": None, "interrupt": None, "output_bytes": 0, "truncated": False,
          "operation": False}
# The reader may already have the interrupt before the main thread starts the
# queued cell. Only an exec actually received can be cancelled this way.
_queued_cells = {}


def _read_exact(n):
    buf = bytearray()
    while len(buf) < n:
        chunk = os.read(IN_FD, n - len(buf))
        if not chunk:
            if buf:
                raise ProtocolError("truncated frame")
            return None
        buf += chunk
    return bytes(buf)


def read_frame():
    header = _read_exact(4)
    if header is None:
        return None
    (length,) = struct.unpack(">I", header)
    if length > MAX_FRAME:
        raise ProtocolError(f"frame of {length} bytes")
    payload = _read_exact(length)
    if payload is None:
        raise ProtocolError("truncated frame")
    return json.loads(payload)


# Frames are written by a dedicated thread. KeyboardInterrupt is only ever
# raised in the main thread, so it can no longer cut a frame in half;
# SimpleQueue.put is implemented in C and cannot be interrupted midway.
_outbox = queue.SimpleQueue()


def send(message):
    data = json.dumps(message, ensure_ascii=False).encode("utf-8")
    if len(data) > MAX_FRAME:
        raise ProtocolError(f"outgoing frame of {len(data)} bytes")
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
            self.buffer += last
            _state["truncated"] = True
            self.flush()
            return len(text)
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
_SYNC = b"\x00\x1borcharness-sync\x00"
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
                         name=f"orcharness-fd{fd}").start()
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
    worktree (task instructions often give absolute paths). Paths outside it
    stay absolute, for the harness to refuse. Always with `/`: the harness
    refuses `\\`, so that a protected path has a single spelling."""
    path = os.path.abspath(path)
    try:
        relative = os.path.relpath(path, _ROOT)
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
    """`orcharness` in user code: the harness checks and journals calls it receives."""

    def __init__(self):
        self._next = 0
        self._pending = {}
        self._lock = threading.Lock()
        self._job_statuses = {}

    def call(self, method, **params):
        if method.startswith("audit."):
            raise HostError(f"{method} is the harness's own")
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
        With its absolute path, one of an additional folder the user approves file by file.
        An existing file whose lines all end with CRLF keeps CRLF endings."""
        path = _worktree_relative(path)
        text = str(text)
        if "\r" not in text and _ends_lines_with_crlf(os.path.join(_ROOT, path)):
            text = text.replace("\n", "\r\n")
        return self.call("fs.write", path=path, text=text)

    def info(self):
        return self.call("env.info")

    def report(self, kind, detail):
        """Record an environment problem for the operator (a missing file, a credential that
        does not work, a tool that fails without an error). Returns at once; the cell goes on."""
        self.call("problem.report", kind=kind, detail=str(detail))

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
        if path is not None and os.path.abspath(path) != _ROOT:
            params["path"] = _worktree_relative(path)
        return GrepResult(self.call("search.grep", **params))

    def guide(self, name):
        """The instructions of a kind of work your instructions name, read when it comes up."""
        return self.call("guide.read", name=str(name))["text"]

    def skill(self, name):
        """The skill `name` listed in your instructions: a SkillResult that prints its
        SKILL.md, then its files. `.content` is the SKILL.md, `.path` the skill's folder
        (relative to the working directory, or absolute), `.files` its files within it."""
        return SkillResult(self.call("skill.load", name=str(name)))

    def _mcp_call(self, method, **params):
        """`call`, its error shown as _mcp_error_text: a server can never start a line."""
        try:
            return self.call(method, **params)
        except HostError as error:
            raise HostError(_mcp_error_text(error)) from None

    def _native_mcp(self, server, tool, arguments):
        """A native MCP tool the engine called (`codemode: false`): the same call as
        `tools[server][tool](...)`, its JSON arguments as the engine sent them."""
        return McpServer(self, server)[tool](_json_module.loads(arguments))

    def _native_resources(self, tool, arguments):
        """OpenCode's resource tools the engine called: `list_mcp_resources` as
        `tools[server].resources()`, `read_mcp_resource` as `tools[server].read(uri)`."""
        arguments = _json_module.loads(arguments)
        server = McpServer(self, str(arguments.get("server") or ""))
        if tool == "list_mcp_resources":
            return server.resources()
        return server.read(arguments.get("uri") or "")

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
        return ("<orcharness host: write_file(path, text), info(), grep(pattern, path=None, ...), "
                "skill(name), tools (MCP), "
                "show(image, label=None), call(method, **params)>")


class SkillResult(str):
    """Result of orcharness.skill: the text it prints, its SKILL.md then its files, so
    that it slices, measures and searches as the text the instructions announce
    (`s[:3500]`, `len(s)`, `"x" in s`). Its fields stay readable: `name`, `description`,
    `path` (the skill's folder), `content` (its SKILL.md, `truncated` if cut) and `files`
    (paths within the folder), as attributes and as `s["content"]` or `s.get("files")`."""

    def __new__(cls, fields):
        fields = dict(fields or {})
        out = [(fields.get("content") or "").rstrip("\n")]
        if fields.get("truncated"):
            out.append("[SKILL.md cut: read the rest from its file]")
        out.append(f"Files of the skill, in {fields.get('path') or ''}:")
        out.extend(f"  {name}" for name in fields.get("files") or [])
        text = super().__new__(cls, "\n".join(out))
        text._fields = fields
        return text

    @property
    def content(self):
        return self._fields.get("content") or ""

    @property
    def path(self):
        return self._fields.get("path") or ""

    @property
    def files(self):
        return list(self._fields.get("files") or [])

    def get(self, key, default=None):
        return self._fields.get(key, default)

    def __getitem__(self, key):
        if isinstance(key, str):
            return self._fields[key]
        return str.__getitem__(self, key)

    def __repr__(self):
        return str.__str__(self)


# `orcharness.service`: set on `Host` only when the task has the helper (init `helpers`).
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


class HostResult(dict):
    """What a host command left: `exitCode`, `output`, `timedOut`, `truncated`. Prints as a
    terminal shows it, the end of a long output: `r["output"]` holds what was kept."""

    # Within what a cell's last value shows (`REPR_LIMIT`), its header and status included:
    # the end of a build, its error and `[exit 1]`, are what the model must read.
    SHOWN = REPR_LIMIT - 200

    def __repr__(self):
        text = (self.get("output") or "").rstrip("\n")
        cut = len(text) - self.SHOWN
        if cut > 0:
            text = f"[{cut} characters before this in r['output']]\n" + text[cut:]
        ended = ("timed out" if self.get("timedOut") else f"signal {self['signal']}"
                 if self.get("signal") else f"exit {self.get('exitCode')}")
        return f"{text}\n[{ended}]".lstrip("\n")

    __str__ = __repr__


def _host_command(self, argv, reason, cwd=None, timeout=None):
    """Ask the operator to run exactly this argument vector on the host, in `cwd` (this
    kernel's current folder by default), for `timeout` seconds at most."""
    params = {"argv": argv, "reason": reason, "cwd": os.fspath(cwd or os.getcwd())}
    if timeout is not None:
        params["timeout"] = timeout
    return HostResult(self.call("command.once", **params))


def _fetch(self, url, max_chars=20000):
    """Fetch a public WebPage. Use .text for its untrusted text."""
    reply = self.call("web.fetch", url=url, max_chars=max_chars)
    return WebPage({"note": reply["note"], **reply})


def _web_search(self, query, max_results=8):
    """Search the public web for titles, URLs and snippets."""
    return WebSearchResults(self.call("web.search", query=query, max_results=max_results))


class ServiceResponse(dict):
    """Answer of orcharness.service: `status`, `headers` (lower-case names), `text`."""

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


def _mcp_bounded(lines, hidden, what, note=MCP_NOTE):
    """`lines` printed under `note`, at most MCP_PRINT_BYTES of UTF-8 in all: the
    lines past the bound are dropped and counted. `hidden` items were already left out."""
    out, size = [note], len(note.encode())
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
                   "narrow it with tools.search(query, server=...)]")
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


def _mcp_error_text(error):
    """An MCP HostError as the model reads it: quoted and escaped on one line, so text
    of the server's can neither start a line nor pass for the harness's."""
    return _mcp_quoted(str(error), MCP_HOST_ERROR_CHARS)


def _mcp_segment(name, reserved=()):
    """One step of a tool's path as the model writes it: `.name` for a short ASCII
    identifier, else `["name"]`, quoted and escaped as _mcp_quoted does (a valid Python
    string until it is cut). A name starting with `_` or in `reserved` takes brackets:
    as an attribute it would reach the object's own."""
    name = str(name)
    if (name.isascii() and name.isidentifier() and not keyword.iskeyword(name)
            and not name.startswith("_") and name not in reserved
            and len(name) <= MCP_NAME_CHARS):
        return "." + name
    return "[" + _mcp_quoted(name, MCP_NAME_CHARS) + "]"


def _mcp_path(server, tool=None):
    """How the model calls `tool` of `server` (`tools.gh.search`, `tools["a-b"]["c-d"]`),
    or reaches the server itself."""
    path = "tools" + _mcp_segment(server, MCP_CATALOG_ATTRIBUTES)
    return path if tool is None else path + _mcp_segment(tool, MCP_SERVER_ATTRIBUTES)


class McpCatalog:
    """`tools` in a cell: the task's MCP servers as OpenCode's code mode shows them.
    `tools.<server>.<tool>(...)`, or `tools["my-server"]["my-tool"](...)` for a name
    that is not an identifier; `print(tools)` lists the servers with their tool
    counts, no signature; `tools.search(query)` finds tools with their schemas. The
    harness reaches every server, after its policy."""

    def __init__(self, host):
        self._host = host

    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        return McpServer(self._host, name)

    def __getitem__(self, name):
        return McpServer(self._host, str(name))

    # Without these, Python iterates through __getitem__(0), (1), ... which never ends
    # (issue #143). The names are those print(tools) shows, out-of-reach servers included.
    def _names(self):
        tools, errors = _mcp_entries(self._host._mcp_call("mcp.tools"))
        return sorted({server for server, _ in tools} | set(errors))

    def __iter__(self):
        return iter(self._names())

    def __len__(self):
        return len(self._names())

    def __contains__(self, name):
        return name in self._names()

    def search(self, query="", server=None, limit=MCP_SEARCH_LIMIT, offset=0):
        """The tools that match words of `query`, ranked as OpenCode's code mode does
        (`_mcp_rank`), else those holding a word as a substring; an exact path
        (`tools.gh.search_issues` or `gh.search_issues`) gives that tool alone, and an
        empty query every tool. `server` keeps one server's, and lists all of them when
        nothing of it matches. An McpSearch of at most `limit` (1 to
        MCP_SEARCH_MAX) {path, server, name, description, inputSchema} items from
        `offset`, with `remaining` and `next` ({"offset": n} or None) as OpenCode's.
        Reads the servers' listings: it calls no tool and asks no approval."""
        if type(limit) is not int or not 1 <= limit <= MCP_SEARCH_MAX:
            raise HostError(f"limit must be an integer from 1 to {MCP_SEARCH_MAX}")
        if type(offset) is not int or offset < 0:
            raise HostError("offset must be an integer from 0")
        params = {} if server is None else {"server": str(server)}
        listing = self._host._mcp_call("mcp.tools", **params)
        return McpSearch(listing, str(query or ""), limit, offset, scoped=server is not None)

    def __repr__(self):
        tools, errors = _mcp_entries(self._host._mcp_call("mcp.tools"))
        counts = {}
        for server, _ in tools:
            counts[server] = counts.get(server, 0) + 1
        for server in errors:
            counts.pop(server, None)
        lines = [f"- {_mcp_path(server)} ({_mcp_count(n)}, none shown)"
                 for server, n in sorted(counts.items())]
        if not lines and not errors:
            lines.append("no MCP tool is available")
        else:
            lines.append("Find a tool and its input schema with tools.search(query); "
                         "do not guess tool names.")
        return _mcp_bounded(lines + _mcp_error_lines(errors), 0, "lines")

    __str__ = __repr__


def _mcp_collision(tool):
    """What the harness says of a tool whose OpenCode name another shares: it is not
    offered, its calls are refused. Quoted: it names tools of the servers."""
    note = tool.get("collision")
    return f" [{_mcp_quoted(note, MCP_DESCRIBE_CHARS)}]" if note else ""


def _mcp_count(n):
    return "1 tool" if n == 1 else f"{n} tools"


class McpServer:
    """`tools.<server>`: its tools as attributes or items; prints one line per tool."""

    def __init__(self, host, server):
        self._host = host
        self._server = server

    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        return McpTool(self._host, self._server, name)

    def __getitem__(self, name):
        return McpTool(self._host, self._server, str(name))

    # Its tool names, in the order print(tools.<server>) shows them; a server out of
    # reach raises the same quoted error as printing it.
    def _names(self):
        tools, _ = _mcp_entries(self._host._mcp_call("mcp.tools", server=self._server))
        return [tool.get("name") for _, tool in tools]

    def __iter__(self):
        return iter(self._names())

    def __len__(self):
        return len(self._names())

    def __contains__(self, name):
        return name in self._names()

    def resources(self):
        """The server's resources and resource templates (OpenCode's
        `list_mcp_resources`): an McpResources. Reads the server's listing: no approval."""
        return McpResources(self._host._mcp_call("mcp.resources", server=str(self._server)))

    def read(self, uri):
        """Reads one resource by its exact URI (from resources(), an expanded
        uriTemplate, or the user), as OpenCode's `read_mcp_resource`: an McpResource.
        Decided like a tool call, by the user's MCP rules then the mode."""
        return McpResource(self._host._mcp_call("mcp.read", server=str(self._server),
                                                uri=str(uri)))

    def __repr__(self):
        listing = self._host._mcp_call("mcp.tools", server=self._server)
        tools, errors = _mcp_entries(listing)
        lines = [f"{_mcp_path(self._server)}: {_mcp_count(len(tools))}"]
        # Under its server's line: each tool by the step that reaches it from there.
        lines.extend(f"  {_mcp_segment(tool.get('name'), MCP_SERVER_ATTRIBUTES)}: "
                     f"{_mcp_quoted(tool.get('description'), MCP_TOOL_CHARS)}"
                     f"{_mcp_collision(tool)}"
                     for _, tool in tools)
        return _mcp_bounded(lines + _mcp_error_lines(errors), 0, "lines")

    __str__ = __repr__


class McpTool:
    """`tools.<server>.<tool>`: call it with the tool's arguments, as keywords
    (`tools.gh.search(query="x")`) or as one dict (`tools.gh.search({"from": 1})`).
    Returns an McpResult. Prints the tool's description and input schema."""

    def __init__(self, host, server, name):
        self._host = host
        self._server = server
        self._name = name

    def __call__(self, *args, **arguments):
        if args:
            if len(args) > 1 or arguments or not isinstance(args[0], dict):
                raise HostError(f"{_mcp_path(self._server, self._name)} takes its arguments "
                                "as keywords or as one dict")
            arguments = args[0]
        return McpResult(self._host._mcp_call("mcp.call", server=str(self._server),
                                              tool=str(self._name), arguments=arguments))

    def __repr__(self):
        listing = self._host._mcp_call("mcp.tools", server=self._server)
        tools, _ = _mcp_entries(listing)
        for _, tool in tools:
            if tool.get("name") == self._name:
                return (f"{MCP_NOTE}\n{_mcp_path(self._server, self._name)}: "
                        f"{_mcp_quoted(tool.get('description'), MCP_DESCRIBE_CHARS)}\n"
                        f"inputSchema: {json.dumps(tool.get('inputSchema'))}")
        raise HostError(f"no tool {_mcp_path(self._server, self._name)}: "
                        "tools.search(query) finds one")

    __str__ = __repr__


def _mcp_exact(query):
    """(server, tool) an exact path names (`tools.gh.x`, `gh.x`, `tools["a"]["b"]`), or None."""
    text = query.strip()
    if text.startswith("tools"):
        try:
            node = ast.parse(text, mode="eval").body
        except SyntaxError:
            node = None
        steps = []
        while isinstance(node, (ast.Attribute, ast.Subscript)):
            if isinstance(node, ast.Attribute):
                steps.append(node.attr)
            elif isinstance(node.slice, ast.Constant) and isinstance(node.slice.value, str):
                steps.append(node.slice.value)
            else:
                return None
            node = node.value
        if isinstance(node, ast.Name) and node.id == "tools" and len(steps) == 2:
            return steps[1], steps[0]
        return None
    parts = text.split(".")
    return (parts[0], parts[1]) if len(parts) == 2 and all(parts) else None


class McpSearch(list):
    """Result of tools.search: [{path, server, name, description, inputSchema}, ...] as
    the servers sent them, best match first; `remaining` matches after these, `next`
    ({"offset": n} or None), `unavailable` {server: error} for the servers out of
    reach. Prints one quoted line per match and its schema, MCP_PRINT_BYTES in all."""

    def __init__(self, listing, query, limit, offset, scoped=False):
        tools, self.unavailable = _mcp_entries(listing)
        self.unmatched = False
        exact = _mcp_exact(query)
        found = [(server, tool) for server, tool in tools
                 if exact is not None and (server, tool.get("name")) == exact]
        if found:
            ranked = found[:1]
        else:
            ranked = _mcp_rank(tools, query) or _mcp_substring(tools, query)
            if not ranked and scoped and tools and _mcp_words(query):
                # One server's tools are few: show them all rather than nothing.
                self.unmatched = True
                ranked = sorted(tools, key=lambda item: (item[0], str(item[1].get("name"))))
        page = ranked[offset:offset + limit]
        self.remaining = max(0, len(ranked) - offset - len(page))
        self.next = {"offset": offset + len(page)} if self.remaining else None
        super().__init__({"path": _mcp_path(server, tool.get("name")), "server": server,
                          **tool} for server, tool in page)

    def __str__(self):
        lines = []
        for t in self:
            lines.append(f"{t['path']}: {_mcp_quoted(t.get('description'), MCP_SEARCH_CHARS)}"
                         f"{_mcp_collision(t)}")
            lines.append(f"  inputSchema: {_mcp_schema(t.get('inputSchema'))}")
        if self.unmatched:
            lines.insert(0, "no tool of this server matches the query: here are all its tools")
        if not self:
            lines.append("no tool matches: try other words, or print(tools)")
        if self.remaining:
            lines.append(f"[{self.remaining} more match: tools.search(..., "
                         f"offset={self.next['offset']}) or a narrower query]")
        return _mcp_bounded(lines + _mcp_error_lines(self.unavailable), 0, "lines")

    __repr__ = __str__


# tools.search ranks as OpenCode's code mode does (packages/codemode/src/codemode/tool-runtime.ts,
# MIT): field-weighted BM25 (k1 1.2, b 0.75) over a tool's name, server, description and
# parameters, a query word of 4+ letters also matching the longer words it starts with,
# and a preference for short names. Codex's tool search is BM25 over the same fields.
MCP_FIELD_WEIGHTS = (("name", 3.0), ("server", 2.0), ("description", 1.0), ("parameters", 0.3))
MCP_K1 = 1.2
MCP_LENGTH_NORMALIZATION = 0.75
MCP_BREVITY_BOOST = 0.5
MCP_PREFIX_WEIGHT = 0.3


def _mcp_stem(word):
    """Plural endings only: `settings` -> `setting`, `statuses` -> `status`."""
    if len(word) > 4 and word.endswith("ies"):
        return word[:-3] + "y"
    if len(word) > 4 and re.search(r"(?:ss|sh|ch|x|z|us)es$", word):
        return word[:-2]
    if len(word) > 2 and word.endswith("s") and not re.search(r"(?:ss|us|is)$", word):
        return word[:-1]
    return word


def _mcp_words(text):
    """Words split at case changes and non-alphanumerics (`listUserGroups` -> list, user,
    groups), accented letters kept, plus each camelCase word whole, stemmed."""
    text = unicodedata.normalize("NFC", str(text or ""))
    words = []
    for word in re.findall(r"[^\W_]+", text):
        start = 0
        for i in range(1, len(word)):
            previous, char = word[i - 1], word[i]
            if char.isupper() and (previous.islower() or previous.isdigit()
                    or (previous.isupper() and i + 1 < len(word) and word[i + 1].islower())):
                words.append(word[start:i].lower())
                start = i
        if start:
            words.append(word[start:].lower())
        words.append(word.lower())
    return [_mcp_stem(word) for word in words]


def _mcp_parameters(schema):
    """The names and descriptions of a tool's top-level parameters."""
    properties = schema.get("properties") if isinstance(schema, dict) else None
    if not isinstance(properties, dict):
        return ""
    return " ".join(f"{name} {spec.get('description', '') if isinstance(spec, dict) else ''}"
                    for name, spec in properties.items())


def _mcp_rank(tools, query):
    """(server, tool) pairs that match words of `query`, best first, then by path; every
    tool by path for an empty query."""
    by_path = lambda item: (item[0], str(item[1].get("name")))
    terms = _mcp_words(query)
    if not terms:
        return [] if query else sorted(tools, key=by_path)
    if not tools:
        return []
    fields = [{"name": _mcp_words(tool.get("name")), "server": _mcp_words(server),
               "description": _mcp_words(tool.get("description")),
               "parameters": _mcp_words(_mcp_parameters(tool.get("inputSchema")))}
              for server, tool in tools]
    average = {field: (sum(len(entry[field]) for entry in fields) / len(fields)) or 1
               for field, _ in MCP_FIELD_WEIGHTS}
    postings = {}
    for position, entry in enumerate(fields):
        weights = {}
        for field, field_weight in MCP_FIELD_WEIGHTS:
            weight = field_weight / (1 - MCP_LENGTH_NORMALIZATION
                                     + MCP_LENGTH_NORMALIZATION * len(entry[field]) / average[field])
            for word in entry[field]:
                weights[word] = weights.get(word, 0) + weight
        for word, weight in weights.items():
            postings.setdefault(word, {})[position] = weight
    scores = {}
    for term in terms:
        # Each tool counts a query word once, through its best-scoring match.
        best = {}
        candidates = [(term, 1.0)]
        if len(term) >= 4:
            candidates += [(word, MCP_PREFIX_WEIGHT) for word in postings
                           if word != term and word.startswith(term)]
        for word, factor in candidates:
            posting = postings.get(word)
            if not posting:
                continue
            idf = math.log(1 + (len(fields) - len(posting) + 0.5) / (len(posting) + 0.5))
            for position, weight in posting.items():
                score = factor * idf * weight * (MCP_K1 + 1) / (weight + MCP_K1)
                if score > best.get(position, 0):
                    best[position] = score
        for position, score in best.items():
            scores[position] = scores.get(position, 0) + score
    boosted = {position: score * (1 + MCP_BREVITY_BOOST / max(1, len(fields[position]["name"])))
               for position, score in scores.items()}
    order = sorted(boosted, key=lambda position: (-boosted[position], by_path(tools[position])))
    return [tools[position] for position in order]


def _mcp_substring(tools, query):
    """When no whole word matches: tools whose name (2 points) or description (1 point)
    holds a word of `query` as a substring (`n` in `000nnn`), best first, then by path."""
    terms = [term for term in query.lower().split() if term]
    scored = []
    for server, tool in tools:
        name = str(tool.get("name") or "").lower()
        text = str(tool.get("description") or "").lower()
        score = sum(2 if term in name else 1 if term in text else 0 for term in terms)
        if score:
            scored.append((-score, server, name, tool))
    scored.sort(key=lambda item: item[:3])
    return [(server, tool) for _, server, _, tool in scored]


def _mcp_schema(schema):
    """A schema as ASCII JSON on one line, cut to MCP_DESCRIBE_CHARS on screen."""
    text = json.dumps(schema)
    if len(text) > MCP_DESCRIBE_CHARS:
        return text[:MCP_DESCRIBE_CHARS] + "… [cut: print the tool for its whole schema]"
    return text


class McpResult(dict):
    """Result of a call of tools.<server>.<tool>, as the server sent it: `content` (text, image, resource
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
        shown = {item.get("part"): item for item in self.get("orcharnessImages") or []}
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


class McpResources(dict):
    """Result of tools.<server>.resources(): `resources` [{uri, name, description,
    mimeType}] and `resourceTemplates` [{uriTemplate, name, description}] as the server
    sent them. Prints one quoted line each, MCP_PRINT_BYTES in all."""

    def __str__(self):
        lines = []
        for item in self.get("resources") or []:
            lines.append(f"- {_mcp_quoted(item.get('uri'), MCP_NAME_CHARS)} "
                         f"{_mcp_quoted(item.get('name'), MCP_NAME_CHARS)}: "
                         f"{_mcp_quoted(item.get('description'), MCP_TOOL_CHARS)}")
        for item in self.get("resourceTemplates") or []:
            lines.append(f"- template {_mcp_quoted(item.get('uriTemplate'), MCP_NAME_CHARS)} "
                         f"{_mcp_quoted(item.get('name'), MCP_NAME_CHARS)}: "
                         f"{_mcp_quoted(item.get('description'), MCP_TOOL_CHARS)}")
        if not lines:
            lines.append("no MCP resource is available")
        return _mcp_bounded(lines, 0, "lines", MCP_RESOURCE_NOTE)

    __repr__ = __str__


class McpResource(dict):
    """Result of tools.<server>.read(uri): `contents` [{uri, mimeType, text | blob}] as the
    server sent it. `.text` joins its text parts, whole; printing quotes each on one line,
    cut to MCP_RESOURCE_CHARS, and only names a binary part."""

    @property
    def text(self):
        return "\n".join(part.get("text", "") for part in self.get("contents") or []
                         if isinstance(part.get("text"), str))

    def __str__(self):
        out = [MCP_RESOURCE_NOTE]
        for part in self.get("contents") or []:
            head = (f"{_mcp_quoted(part.get('uri'), MCP_NAME_CHARS)} "
                    f"{_mcp_quoted(part.get('mimeType'), MCP_NAME_CHARS)}")
            if isinstance(part.get("text"), str):
                out.append(f"{head}: {_mcp_quoted(part['text'], MCP_RESOURCE_CHARS)}")
            else:
                out.append(f"{head}: [blob {len(part.get('blob') or '')} base64 chars]")
        return "\n".join(out)

    __repr__ = __str__


class GrepResult(dict):
    """Result of orcharness.grep: `matches` (files with their lines), `files`, `lines`,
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
    """An image orcharness.show attached to the result of the cell: `sha256`, `mimeType`,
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
        return reason + " (Pillow is not installed in this kernel: orcharness.show cannot shrink or convert it)"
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
    """(bytes, label) of what orcharness.show was given."""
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
    raise TypeError("orcharness.show expects a file path, image bytes, a matplotlib figure or axes, "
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
    source = os.environ.pop("ORCHARNESS_KERNEL_FONT_CACHE", None)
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


def _seed_git_identity():
    """The name and email of the user's commits, in this kernel's own git settings unless
    it has some: the user's file is hidden from it, with the helpers and signing it names.
    Written here and not by the host, for the reason of `_seed_font_cache`."""
    name = os.environ.pop("ORCHARNESS_KERNEL_GIT_NAME", None)
    email = os.environ.pop("ORCHARNESS_KERNEL_GIT_EMAIL", None)
    if not name or not email:
        return
    path = os.environ.get("GIT_CONFIG_GLOBAL") or os.path.expanduser("~/.gitconfig")

    def quoted(text):
        return '"' + text.replace("\\", "\\\\").replace('"', '\\"').replace("\n", " ") + '"'

    try:
        with open(path, "x", encoding="utf-8") as settings:
            settings.write(f"[user]\n\tname = {quoted(name)}\n\temail = {quoted(email)}\n")
    except OSError:
        pass


def _prepare_pip():
    """pip 24.2 and later check certificates through the system, which the sandbox keeps
    closed: the system service would fetch the addresses a certificate names. Its own list
    of authorities instead; an earlier pip has only that one, and refuses the option. Only
    behind the harness's own proxy (`http://<credential>:orcharness@127.0.0.1:<port>`, a
    sandboxed kernel on macOS): a proxy the environment already had keeps pip as it was."""
    import urllib.parse

    try:
        proxy = urllib.parse.urlsplit(os.environ.get("HTTPS_PROXY", ""))
        own = proxy.hostname == "127.0.0.1" and proxy.password == "orcharness"
    except ValueError:
        own = False
    if not own:
        return
    try:
        import ensurepip

        version = tuple(int(part) for part in ensurepip.version().split(".")[:2])
    except Exception:
        return
    if version >= (24, 2):
        os.environ.setdefault("PIP_USE_DEPRECATED", "legacy-certs")


def _prepare_images(host):
    """orcharness.show for the figures a cell leaves open; no screen for matplotlib."""
    _images["host"] = host
    os.environ.setdefault("MPLBACKEND", "Agg")
    sys.meta_path.insert(0, _PyplotShow())


def _say(self, text, *, final=False):
    self.call("chat.say", text=text, final=final)


def _remember(self, text, *, user=False, replaces=None):
    """Propose `text`, one short fact worth knowing in the next sessions of the project (or of
    all the user's projects, with `user=True`), or the correction of the note `replaces`. The
    user approves or refuses it later: nothing waits, and no session reads it before."""
    return self.call("memory.propose", text=str(text), user=bool(user),
                     replaces=None if replaces is None else str(replaces))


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


def _job_diagnostics(self, limit=20):
    """Return job status and selected diagnostics by file, from the retained masked log."""
    return self._host.call("rlm.job_tail", id=self.id, lines=limit, diagnostics=True)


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


def _run_job(encoded, host):
    import select

    # HOME is the job's scratch directory, unless the sandbox shows the user's home.
    scratch = os.environ.get("ORCHARNESS_KERNEL_SCRATCH", os.environ["HOME"])
    env = dict(os.environ, ORCHARNESS_KERNEL_JOB_SCRATCH=scratch)
    try:
        proc = subprocess.Popen(json.loads(encoded), env=env, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    except OSError as error:
        if note := _resource_limit_note(error):
            host.call("job.output", text=note + "\n")
        raise
    decode = codecs.getincrementaldecoder("utf-8")(errors="replace")
    # Jobs have a bounded rolling log on the host. The ordinary cell cap would
    # stop sending here before the host ever saw the last lines.
    # Await each receipt: a fast writer cannot queue unbounded frames in the host.
    with proc.stdout:
        try:
            poll = select.poll()
            poll.register(proc.stdout, select.POLLIN)
            drain_until = None
            while True:
                if drain_until is None and proc.poll() is not None:
                    # A descendant can keep the pipe open after the command exits.
                    drain_until = time.monotonic() + 0.2
                if drain_until is not None and time.monotonic() >= drain_until:
                    break
                if not poll.poll(50):
                    continue
                chunk = os.read(proc.stdout.fileno(), 8192)
                if not chunk:
                    break
                host.call("job.output", text=decode.decode(chunk))
            if rest := decode.decode(b"", final=True):
                host.call("job.output", text=rest)
            status = proc.wait()
            if status == -getattr(signal, "SIGXFSZ", 0) and status != 0:
                if note := _resource_limit_note(OSError(errno.EFBIG, "")):
                    host.call("job.output", text=note + "\n")
            return status
        except KeyboardInterrupt:
            # Cancelled or timed out. Its pipe stays open: a command that prints while it
            # cleans up must not die of SIGPIPE.
            _stop_job(proc)
            raise


# Between the SIGTERM a stopped command gets and the harness's SIGKILL of its group.
# `JOB_INTERRUPT_GRACE` in rlm/jobs.rs waits one second longer.
JOB_STOP_GRACE = 3


def _stop_job(proc):
    """Lets a stopped command clean up (git's index.lock, a half-written file): SIGTERM to the
    kernel's process group, which holds the command and what it started, then a bounded wait
    for the command. What is left is killed with the group when the cell ends."""
    if not hasattr(os, "killpg"):
        return
    # The kernel leads that group: it outlives the signal to report the cell.
    signal.signal(signal.SIGTERM, lambda signum, frame: None)
    try:
        os.killpg(os.getpgrp(), signal.SIGTERM)
        proc.wait(timeout=JOB_STOP_GRACE)
    except (OSError, subprocess.TimeoutExpired):
        pass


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
        return "orcharness.goal"


# The audit hook (`KernelConfig::audit`): what this Python process opens or spawns that
# names a file marked secret is told to the harness before it goes on, so that what it
# taints counts for any exit after it (a web call, a connection through the proxy, Docker).
# Native code opening a file itself (ctypes, a C extension) and what a child process reads
# without its arguments naming it are not seen.
_AUDIT_SPAWNS = frozenset(("subprocess.Popen", "os.system", "os.exec", "os.posix_spawn",
                           "os.spawn"))
# Reports seen while no cell runs (a thread of an earlier cell), told at the next cell's start.
_AUDIT_PENDING = 256
_audit_flush = None


def _install_audit(host, names):
    templates = frozenset(names.get("env_templates") or ())
    whole = frozenset(names.get("names") or ())
    extensions = frozenset(names.get("extensions") or ())
    windows = os.name == "nt"
    accmode = getattr(os, "O_ACCMODE", 3)
    pid = os.getpid()
    local = threading.local()
    pending = {}
    # What this cell told already: by key, and by the open's own arguments (`fast`), which
    # mean the same file until the working folder changes.
    told = {"cell": None, "keys": set(), "fast": set()}
    words = re.compile(r"[^\w.\-/\\~*?\[\]]+")

    def secret(path):
        if windows:
            name = path.replace("/", "\\").rpartition("\\")[2].lower()
        else:
            name = path.rpartition("/")[2].lower()
        if name == ".env":
            return True
        if name.startswith(".env."):
            return name[5:] != "" and name[5:] not in templates
        if name in whole:
            return True
        stem, dot, extension = name.rpartition(".")
        return dot != "" and stem != "" and extension in extensions

    def text(value):
        if isinstance(value, (str, bytes, os.PathLike)):
            return os.fsdecode(value)
        return None

    def call(exec_id, key, method, params):
        with host._lock:
            host._next += 1
            call_id = host._next
            slot = {"event": threading.Event(), "reply": None}
            host._pending[call_id] = slot
        try:
            send({"type": "host_call", "id": call_id, "exec_id": exec_id, "method": method,
                  "params": params})
            while not slot["event"].wait(0.05):
                # The cell ended first: its frames are no longer read. Told to the next one.
                if _state["exec_id"] != exec_id:
                    if len(pending) < _AUDIT_PENDING:
                        pending[key] = (method, params)
                    return
        finally:
            with host._lock:
                host._pending.pop(call_id, None)

    def tell(key, method, params):
        exec_id = _state["exec_id"]
        # No cell runs, or a snapshot or a restore does (a module that loads `.env` when its
        # variables come back): told at the next cell's start.
        if exec_id is None or _state["operation"]:
            if len(pending) < _AUDIT_PENDING:
                pending[key] = (method, params)
            return
        if told["cell"] != exec_id:
            told.update(cell=exec_id, keys=set(), fast=set())
        if key in told["keys"]:
            return
        told["keys"].add(key)
        call(exec_id, key, method, params)

    def report(key, method, params):
        # Never for what telling the harness does itself, nor in a forked child, whose
        # frames nobody reads.
        if getattr(local, "busy", False) or os.getpid() != pid:
            return
        local.busy = True
        try:
            tell(key, method, params)
        except KeyboardInterrupt:
            raise
        except Exception:
            pass
        finally:
            local.busy = False

    def opened(args):
        path = args[0]
        if type(path) is not str:
            if path is None or type(path) is int:
                return
            path = text(path)
            if path is None:
                return
        if not secret(path):
            return
        mode, flags = args[1], args[2]
        # `os.open(name, …, dir_fd=fd)`: relative to that folder, not the working one. The
        # folder, not its descriptor, keys what was told: a closed descriptor's number comes
        # back for another folder.
        folder = getattr(local, "dir_fd", None)
        if folder is not None and not os.path.isabs(path):
            try:
                folder = fd_folder(folder)
            except Exception:
                return
        else:
            folder = None
        fast = (path, mode, flags, folder)
        if told["cell"] is not None and told["cell"] == _state["exec_id"] and fast in told["fast"]:
            return
        if isinstance(mode, str):
            read = "r" in mode or "+" in mode
            write = any(c in mode for c in "wax+")
        elif type(flags) is int:
            read = flags & accmode != os.O_WRONLY
            write = flags & accmode != os.O_RDONLY
        else:
            read, write = True, False
        try:
            path = absolute(path, folder)
        except Exception:
            return
        cell = _state["exec_id"]
        report(("open", path, read, write), "audit.open",
               {"path": path, "read": read, "write": write})
        if cell is not None and told["cell"] == cell == _state["exec_id"]:
            told["fast"].add(fast)

    def spawned(event, args):
        if event == "subprocess.Popen":
            argv, cwd = args[1], args[2]
        elif event == "os.system":
            argv, cwd = args[0], None
        elif event == "os.spawn":
            argv, cwd = args[2], None
        else:
            argv, cwd = args[1], None
        items = argv if isinstance(argv, (list, tuple)) else [argv]
        # An empty argument keeps its place (`grep "" .env`).
        texts = [t for t in map(text, items) if t is not None]
        # A secret name, also as an option's attached value (`grep -f.env`), a pattern
        # the shell expands (`.env*`), or a name it unescapes (`cat \.env`): the host
        # resolves it.
        if not any(secret(w) or (w[:1] == "-" and w[1:2] != "-" and secret(w[2:]))
                   or "*" in w or "?" in w or "[" in w or (not windows and "\\" in w)
                   for t in texts for w in words.split(t) if w):
            return
        try:
            cwd = absolute(text(cwd) or os.getcwd(), None)
        except Exception:
            return
        # `os.system` runs one command line in the shell.
        shell = event == "os.system"
        report(("spawn", tuple(texts), cwd, shell), "audit.spawn",
               {"args": texts, "cwd": cwd, "shell": shell})

    def absolute(path, folder):
        """`path` from `folder` (the working one by default), its `..` left to the host,
        which follows links before them as the system does."""
        if os.path.isabs(path):
            return path
        return os.path.join(folder if folder is not None else os.getcwd(), path)

    def fd_folder(fd):
        """The folder an open descriptor stands for."""
        if sys.platform == "darwin":
            import fcntl

            return os.fsdecode(fcntl.fcntl(fd, fcntl.F_GETPATH, bytes(1024)).rstrip(b"\0"))
        return os.readlink(f"/proc/self/fd/{fd}")

    # The audit event of `os.open` does not carry `dir_fd`: it is kept for the hook while
    # the call runs. Still a member of `os.supports_dir_fd`, as the function it wraps.
    real_open = os.open

    def os_open(path, flags, mode=0o777, *, dir_fd=None):
        if dir_fd is None:
            return real_open(path, flags, mode)
        local.dir_fd = dir_fd
        try:
            return real_open(path, flags, mode, dir_fd=dir_fd)
        finally:
            local.dir_fd = None

    os_open.__doc__ = real_open.__doc__
    if real_open in os.supports_dir_fd:
        os.supports_dir_fd.add(os_open)
    os.open = os_open

    def renamed(args):
        path = text(args[1])
        if path is None or not secret(path):
            return
        try:
            # Relative to `dst_dir_fd` when given (`os.replace(…, dst_dir_fd=fd)`); a
            # negative one is the working folder (`AT_FDCWD`).
            fd = args[3] if len(args) > 3 else None
            folder = fd if type(fd) is int and fd >= 0 else None
            path = absolute(path, None if folder is None else fd_folder(folder))
        except Exception:
            return
        report(("open", path, False, True), "audit.open",
               {"path": path, "read": False, "write": True})

    def hook(event, args):
        if event == "open":
            opened(args)
        elif event == "os.chdir":
            told["fast"] = set()
        elif event == "os.rename":
            # A file written elsewhere then put in place (`os.replace`, `shutil.move`).
            renamed(args)
        elif event in _AUDIT_SPAWNS:
            spawned(event, args)

    def flush(exec_id):
        while pending:
            key, (method, params) = pending.popitem()
            told["keys"].discard(key)
            report(key, method, params)

    global _audit_flush
    _audit_flush = flush
    sys.addaudithook(hook)


def _send_result(result):
    """The cell's result frame."""
    data = json.dumps(result, ensure_ascii=False).encode("utf-8")
    if len(data) > MAX_FRAME:
        raise ProtocolError(f"outgoing frame of {len(data)} bytes")
    _outbox.put(struct.pack(">I", len(data)) + data)


def _short_repr(value):
    try:
        text = repr(value)
    except Exception as error:  # a broken __repr__ must not lose the result
        text = f"<repr failed: {type(error).__name__}>"
    if len(text) > REPR_LIMIT:
        text = text[:REPR_LIMIT] + f"... [{len(text) - REPR_LIMIT} characters omitted]"
    return text


def _format_error(error):
    tb = error.__traceback__
    while tb is not None and tb.tb_frame.f_code.co_filename != CELL:
        tb = tb.tb_next
    text = "".join(traceback.format_exception(type(error), error, tb)).rstrip()
    note = _resource_limit_note(error)
    return text if not note else f"{text}\n{note}"


def _resource_limit_note(error):
    scope = os.environ.get("ORCHARNESS_KERNEL_PROCESS_LIMIT_SCOPE")
    if sys.platform != "linux" or scope not in ("cgroup", "uid"):
        return None
    import resource

    if isinstance(error, OSError) and error.errno == errno.EFBIG:
        limit, _ = resource.getrlimit(resource.RLIMIT_FSIZE)
        return f"File size limit: each output file is capped at {limit} bytes."
    if ((isinstance(error, OSError) and error.errno == errno.EAGAIN)
            or (isinstance(error, RuntimeError) and str(error) == "can't start new thread")):
        limit = os.environ["ORCHARNESS_KERNEL_PROCESS_LIMIT_TASKS"]
        holder = "this kernel" if scope == "cgroup" else "the real user across all their processes"
        if scope == "uid":
            limit, _ = resource.getrlimit(resource.RLIMIT_NPROC)
        return (f"If a process or thread could not start, the limit of {limit} tasks for "
                f"{holder} may have been reached. Use fewer concurrent processes or threads.")
    return None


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
    status, value, error = "ok", None, None
    try:
        with _state_lock:
            if _queued_cells.pop(exec_id, False):
                raise KeyboardInterrupt
            _state.update(exec_id=exec_id, interrupt=None, output_bytes=0, truncated=False)
        try:
            # What a thread opened between two cells counts before this one runs.
            if _audit_flush is not None:
                _audit_flush(exec_id)
            value = _execute_cell(message.get("code", ""), namespace)
        finally:
            with _state_lock:
                # The cell's code is over: a pending interrupt is no longer sent nor raised.
                _state["interrupt"] = "closed"
            _flush_outputs()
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
    return result


# The namespace kept across a restart of the harness (`src/state.rs`). The kernel pickles
# and loads; the harness keeps the file out of every sandbox, checks its hash and composes
# every sentence. Names the kernel itself provides are never saved.
STATE_KEEP_OUT = frozenset(("orcharness", "HostError"))
# Names listed in an answer; what a frame carries stays far under MAX_FRAME.
STATE_NAMES = 500
STATE_NAME_CHARS = 64
_NO_FOLLOW = getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_BINARY", 0)
# The snapshot file: this line, then records `kind (m: module, v: value), name length
# (u16), name, blob length (u64), blob`, little-endian. No pickle frames the records.
# Existing snapshots use this format marker.
STATE_MAGIC = b"termorch-kernel-state 2\n"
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


def _state_display_name(name):
    return name if len(name) <= STATE_NAME_CHARS else name[:STATE_NAME_CHARS] + "…"


def _state_summary(names, skipped):
    shown = [_state_display_name(name) for name in sorted(names)[:STATE_NAMES]]
    failures = [dict(skip, name=_state_display_name(skip["name"])) for skip in skipped[:STATE_NAMES]]
    return shown, failures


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
# The host tells us which candidate is durable. Keep its exact record order
# even if later attempts failed after producing a file.
_checkpoint_names = (None, ())
_candidate_names = (None, ())


def _report_removed(message, namespace):
    global _checkpoint_names
    previous = message.get("previous_sha256")
    if previous is None:
        return
    if previous == _candidate_names[0]:
        _checkpoint_names = _candidate_names
    digest, names = _checkpoint_names
    if previous != digest:
        return
    removed = bytearray((len(names) + 7) // 8)
    for index, name in enumerate(names):
        if name is not None and name not in namespace:
            removed[index // 8] |= 1 << (index % 8)
    removed = removed.rstrip(b"\0")
    if removed:
        send({"type": "snapshot_removed", "id": message["id"], "bits": removed.hex()})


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
    global _slow_snapshot, _candidate_names
    # `tools` is the kernel's own unless a cell bound the name to something else.
    names = [(name, value) for name, value in list(namespace.items())
             if _state_name(name) and not isinstance(value, McpCatalog)]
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
    sha256 = digest.hexdigest()
    _candidate_names = (sha256, tuple(saved))
    saved, skipped = _state_summary(saved, skipped)
    return {"saved": saved, "skipped": skipped,
            "bytes": out.used, "sha256": sha256}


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
    global _checkpoint_names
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
    restored, failed = {}, []
    records = _records(data)
    excluded = bytes(message.get("excluded", ()))
    names = [None] * len(records)
    for index, (module, name, blob) in enumerate(records):
        if (index // 8 < len(excluded) and excluded[index // 8] & (1 << (index % 8))
                or not _state_name(name)):
            continue
        try:
            if module:
                restored[name] = importlib.import_module(str(blob, "utf-8"))
            else:
                restored[name] = pickle.loads(blob)
            names[index] = name
        except (Exception, SystemExit):
            failed.append({"name": name, "reason": "load_failed"})
    namespace.update(restored)
    _checkpoint_names = (message["sha256"], tuple(names))
    names, failures = _state_summary(restored, failed)
    return {"restored": names, "failed": failures}


def _state_operation(message, namespace):
    """A snapshot or a restore, between cells; interruptible as a cell is, silent."""
    snapshot = message["type"] == "snapshot"
    reply = {"type": "saved" if snapshot else "restored", "id": message["id"]}
    try:
        with _state_lock:
            # `truncated`: what a `__reduce__` prints goes nowhere.
            _state.update(exec_id=message["id"], interrupt=None, output_bytes=0, truncated=True,
                          operation=True)
        try:
            if snapshot:
                _report_removed(message, namespace)
            reply.update((_snapshot if snapshot else _restore)(message, namespace))
        finally:
            with _state_lock:
                _state["interrupt"] = "closed"
    except BaseException:  # an interrupt included: nothing the harness would keep
        reply.update({"failed": True} if snapshot else {"refused": True})
    finally:
        with _state_lock:
            _state.update(exec_id=None, interrupt=None, truncated=False, operation=False)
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
                os.write(_diagnostic_fd, f"[orcharness kernel] KeyboardInterrupt raised in cell "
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
        if exec_id in _queued_cells:
            _queued_cells[exec_id] = True
            return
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
    _seed_git_identity()
    _prepare_pip()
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
    helpers = init.get("helpers") or ()
    if "service" in helpers:
        Host.service = _service
    if "host_command" in helpers:
        Host.host_command = _host_command
    if "web" in helpers:
        Host.fetch = _fetch
        Host.web_search = _web_search
    host = Host()
    if "say" in helpers:
        Host.say = _say
    if "memory" in helpers:
        Host.remember = _remember
    if "rlm_jobs" in helpers:
        Host.run = _run_command
        Host.start_job = _start_job
        Host.job = _job
        if "code_mode" in helpers:
            JobHandle.diagnostics = _job_diagnostics
    if "goal" in helpers:
        host.goal = Goal(host)
    _prepare_images(host)
    host.tools = McpCatalog(host)
    namespace = {"__name__": "__main__", "orcharness": host, "HostError": HostError,
                 "tools": host.tools,
                 # A native MCP tool's call (`codemode: false`), as the harness writes it.
                 "_orcharness_kernel_native_mcp": host._native_mcp,
                 "_orcharness_kernel_native_resources": host._native_resources}
    if "job_runner" in helpers:
        namespace["_orcharness_kernel_run_job"] = lambda encoded: _run_job(encoded, host)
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
                    if kind == "exec":
                        with _state_lock:
                            _queued_cells[message["id"]] = False
                    execs.put(message)
                elif kind == "interrupt":
                    _request_interrupt(message.get("id"))
                elif kind == "host_reply":
                    host.deliver(message)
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

    threading.Thread(target=_writer, name="orcharness-writer", daemon=True).start()
    threading.Thread(target=_interrupter, name="orcharness-interrupter", daemon=True).start()
    threading.Thread(target=reader, name="orcharness-reader", daemon=True).start()
    # Last, before any cell: the kernel's own start is not observed.
    if init.get("audit"):
        _install_audit(host, init["audit"])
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
