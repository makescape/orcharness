#!/usr/bin/env python3
"""Run the interactive Claude Code and termorcharness SDK comparison on macOS."""

import argparse
import collections
from datetime import datetime, timezone
import fcntl
import hashlib
import itertools
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import signal
import socket
import sqlite3
import struct
import subprocess
import tempfile
import termios
import time
import traceback
import uuid

from workload import PROMPT, check, expected, fixture, snapshot

ROOT = Path(__file__).resolve().parents[3]
MODEL, EFFORT = "claude-opus-5-5", "medium"
ARMS = ("native-off", "native-on", "termorcharness-sdk")
LIMIT = 120
ANSI = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07]*?(?:\x07|\x1b\\)")


def write_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def transcript_rows(path):
    if not path.exists():
        return []
    # Only consume complete rows. The CLI may still be appending a JSON object.
    raw = path.read_bytes()
    return [json.loads(line) for line in raw.split(b"\n")[:-1] if line]


def finished_answer(rows):
    for row in reversed(rows):
        message = row.get("message", {})
        if row.get("type") == "assistant" and not row.get("isVirtual") and message.get("stop_reason") == "end_turn":
            body = "\n".join(block["text"] for block in message.get("content", []) if block["type"] == "text")
            if body:
                return body, message.get("model")
    return None


def stop_pty(pid, fd):
    if os.waitpid(pid, os.WNOHANG)[0]:
        return
    for sig, grace in ((signal.SIGTERM, 2), (signal.SIGKILL, 3)):
        # The CLI may move to another process group after opening the PTY.
        try:
            group = os.getpgid(pid)
            if group == pid:
                os.killpg(group, sig)
            else:
                os.kill(pid, sig)
        except (ProcessLookupError, PermissionError):
            try:
                os.kill(pid, sig)
            except ProcessLookupError:
                pass
        deadline = time.monotonic() + grace
        while time.monotonic() < deadline:
            if os.waitpid(pid, os.WNOHANG)[0]:
                return
            if select.select([fd], [], [], 0.05)[0]:
                try:
                    os.read(fd, 65536)
                except OSError:
                    time.sleep(0.05)
    raise RuntimeError("Claude CLI did not exit")


def native(claude, case, on, env, started):
    session = str(uuid.uuid4())
    config = Path(env.get("CLAUDE_CONFIG_DIR", str(Path.home() / ".claude"))).expanduser()
    # This benchmark chooses an ASCII, punctuation-free fixture directory name.
    project_key = re.sub(r"[^A-Za-z0-9]", "-", str(case))
    journal = config / "projects" / project_key / f"{session}.jsonl"
    tools = "Read,Glob,Grep,REPL" if on else "Read,Glob,Grep"
    command = [str(claude), "--model", MODEL, "--effort", EFFORT, "--permission-mode", "default",
               "--setting-sources", "", "--strict-mcp-config", "--mcp-config", '{"mcpServers":{}}',
               "--tools", tools, "--session-id", session, "--", PROMPT]
    pid, fd = pty.fork()
    if pid == 0:
        try:
            os.chdir(case)
            os.execve(claude, command, dict(env, TERM="xterm-256color",
                                           CLAUDE_CODE_EXPERIMENTAL_CODE_MODE="1" if on else "0"))
        finally:
            os._exit(127)
    tail = b""
    trusted = activated = False
    try:
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 44, 160, 0, 0))
        while time.monotonic() - started < LIMIT:
            if select.select([fd], [], [], 0.12)[0]:
                chunk = os.read(fd, 65536)
                if not chunk:
                    raise RuntimeError("Claude CLI closed before completing the turn")
                tail = (tail + chunk)[-131072:]
                visible = re.sub(rb"\s+", b"", ANSI.sub(b"", tail))
                if not trusted and b"Yes,Itrustthisfolder" in visible and str(case).encode() in visible:
                    time.sleep(0.6)
                    os.write(fd, b"\x1b[B")
                    time.sleep(0.7)
                    os.write(fd, b"\r")
                    trusted = True
                if on and not activated and b"Yes,turnonCodeMode" in visible:
                    time.sleep(0.6)
                    os.write(fd, b"\x1b[B")
                    time.sleep(0.7)
                    os.write(fd, b"\r")
                    activated = True
            rows = transcript_rows(journal)
            result = finished_answer(rows)
            if result:
                duration = time.monotonic() - started
                repl = any(row.get("replMode") is True for row in rows if row.get("type") == "repl-mode")
                tool_calls = collections.Counter(
                    block["name"] for row in rows if row.get("type") == "assistant"
                    for block in row.get("message", {}).get("content", [])
                    if block.get("type") == "tool_use"
                )
                if on != repl or (on and not tool_calls["REPL"]) or (not on and tool_calls["REPL"]):
                    raise RuntimeError(f"Requested Code Mode={on}; journal records {repl}, tools={dict(tool_calls)}")
                approvals = sum((row.get("permissionDecision") or {}).get("source", "").startswith("user_")
                                for row in rows)
                return {"seconds": duration, "answer": result[0], "model": result[1],
                        "codeMode": repl, "tools": dict(tool_calls), "approvals": approvals,
                        "finish": "final assistant response"}
        raise TimeoutError("Claude did not finish before the deadline. See the private CLI log.")
    finally:
        (case.parent / "terminal.log").write_bytes(tail)
        try:
            stop_pty(pid, fd)
        finally:
            os.close(fd)


def rpc(connection, reader):
    numbers = itertools.count(1)

    def call(method, params=None):
        number = next(numbers)
        message = {"id": number, "method": method, "params": params or {}}
        connection.sendall((json.dumps(message) + "\n").encode())
        for line in reader:
            reply = json.loads(line)
            if reply.get("id") != number:
                continue
            if reply.get("error"):
                raise RuntimeError(reply["error"])
            return reply.get("result")
        raise RuntimeError(f"Harness connection closed during {method}")

    return call


def termorcharness_sdk(termorcharnessd, sdk, claude, case, env, started):
    data = case.parent / "data"
    data.mkdir(mode=0o700)
    task = {"taskId": "desk-code-mode-bench"}
    config = dict(env, TERMORCHARNESS_CLAUDE=str(claude), TERMORCHARNESS_CLAUDE_SDK=str(sdk), TERMORCHARNESS_COMPAT_URL="off",
                  TERMORCHARNESS_FLAGS="claude.sdk=on,kernel.python_env=off,engine.sandbox=on",
                  CLAUDE_CODE_EXPERIMENTAL_CODE_MODE="0")
    with (case.parent / "termorcharnessd.log").open("w", encoding="utf-8") as log, subprocess.Popen(
        [termorcharnessd, "--data", data], stdin=subprocess.DEVNULL, stdout=log, stderr=log, env=config,
    ) as daemon:
        try:
            with socket.socket(socket.AF_UNIX) as connection:
                connection.settimeout(25)
                for _ in range(150):
                    if daemon.poll() is not None:
                        raise RuntimeError("termorcharnessd exited at startup")
                    try:
                        connection.connect(str(data / "termorcharnessd.sock"))
                        break
                    except (FileNotFoundError, ConnectionRefusedError):
                        time.sleep(0.08)
                else:
                    raise RuntimeError("termorcharnessd did not create its socket")
                with connection.makefile("rb") as reader:
                    call = rpc(connection, reader)
                    call("harness_start", dict(task, repo=str(case), engine="claude", account="cli",
                                               placement="folder", permissionMode="plan", consigne=PROMPT,
                                               attachments=[], model=MODEL, effort=EFFORT))
                    # The journal end marker has the same scope as the native final response.
                    with sqlite3.connect(f"file:{data / 'journal.sqlite3'}?mode=ro", uri=True) as db:
                        while time.monotonic() - started < LIMIT:
                            events = [(kind, json.loads(payload)) for kind, payload in db.execute(
                                "SELECT kind, payload FROM events WHERE task_id=? ORDER BY seq",
                                (task["taskId"],))]
                            if any(kind == "turn.finished" for kind, _ in events):
                                break
                            view = next(t for t in call("subscribe")["tasks"] if t["taskId"] == task["taskId"])
                            if view["state"] in {"failed", "closed", "idle"}:
                                # The turn may have finished between the journal read and the state read.
                                if view["state"] != "idle" or view.get("error"):
                                    raise RuntimeError(view.get("error") or f"Unexpected state: {view['state']}")
                            time.sleep(0.12)
                        else:
                            call("harness_interrupt", task)
                            raise TimeoutError("termorcharness did not finish before the deadline")
                    duration = time.monotonic() - started
                    transcript = call("harness_transcript", task)
                    blocks = [b for entry in transcript if entry["role"] == "assistant" for b in entry["content"]]
                    calls = collections.Counter(b["name"] for b in blocks if b["type"] == "tool_use")
                    init = next((p for k, p in events if k == "engine.claude.init"), {})
                    if not calls["run_code"] or not any(server.get("source") == "sdk" and
                       server.get("name") == "kernel" and server.get("status") == "connected"
                       for server in init.get("mcpServers", [])):
                        raise RuntimeError("Missing a successful SDK kernel connection or run_code")
                    if not any(k == "kernel.result" and p.get("outcome", {}).get("status") == "ok"
                               for k, p in events):
                        raise RuntimeError("No successful Python cell")
                    if not any(k == "engine.claude.isolation" and p.get("isolation") == "kernel"
                               for k, p in events):
                        raise RuntimeError("termorcharness did not report kernel isolation")
                    program = next(p for k, p in events if k == "engine.claude.program")
                    if Path(program["path"]).resolve() != claude.resolve():
                        raise RuntimeError("termorcharness ran a different Claude binary")
                    models = [p["model"] for k, p in events if k == "engine.claude.model"]
                    approvals = sum(k == "permission.decided" and p.get("by") == "human"
                                    for k, p in events)
                    call("harness_close", task)
                    call("server_shutdown")
                    daemon.wait(timeout=5)
                    return {"seconds": duration, "answer": "\n".join(b["text"] for b in blocks if b["type"] == "text"),
                            "model": models[-1] if models else init.get("model"), "codeMode": False,
                            "tools": dict(calls), "approvals": approvals, "finish": "turn.finished in journal"}
        finally:
            if daemon.poll() is None:
                daemon.terminate()
                try:
                    daemon.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    daemon.kill()
                    daemon.wait(timeout=5)


def digest(path):
    with path.open("rb") as stream:
        value = hashlib.sha256()
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            value.update(chunk)
        return value.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repeat", type=int, choices=range(1, 7), default=3)
    parser.add_argument("--arm", choices=ARMS, action="append", help="Run a subset for diagnosis")
    parser.add_argument("--out", type=Path, required=True, help="Write compact JSON evidence here")
    parser.add_argument("--termorcharnessd", type=Path, default=ROOT / "target/debug/termorcharnessd")
    parser.add_argument("--sdk", type=Path, default=ROOT / "claude-sdk/dist/termorcharness-claude-sdk")
    args = parser.parse_args()
    claude = shutil.which("claude")
    if not claude:
        parser.error("claude is missing from PATH")
    claude = Path(claude).absolute()
    termorcharnessd, sdk = args.termorcharnessd.resolve(), args.sdk.resolve()
    arms = tuple(dict.fromkeys(args.arm)) if args.arm else ARMS
    binaries = {"claude": claude}
    if "termorcharness-sdk" in arms:
        binaries.update(termorcharnessd=termorcharnessd, sdk=sdk)
    for binary in binaries.values():
        if not os.access(binary, os.X_OK):
            parser.error(f"Missing executable {binary}")
    env = dict(os.environ, DISABLE_AUTOUPDATER="1")
    # A parent Claude session must not supply its nested-session marker.
    env.pop("CLAUDECODE", None)
    version = subprocess.check_output([claude, "--version"], text=True, timeout=10, env=env).strip()
    digests = {name: digest(path) for name, path in binaries.items()}
    runs_dir = Path(tempfile.mkdtemp(prefix="cmbench-", dir="/tmp")).resolve()
    print(f"Private test data: {runs_dir}", flush=True)
    report = {"protocol": 1, "createdUtc": datetime.now(timezone.utc).isoformat(),
              "claudeVersion": version, "sha256": digests, "model": MODEL, "effort": EFFORT,
              "repeat": args.repeat, "arms": arms, "runs": []}
    args.out.parent.mkdir(parents=True, exist_ok=True)
    # Exclusive creation keeps an earlier reference run intact.
    with args.out.open("x", encoding="utf-8") as output:
        output.write("{}\n")
    for repetition in range(args.repeat):
        offset = repetition % len(arms)
        for arm in arms[offset:] + arms[:offset]:
            case = runs_dir / f"r{repetition + 1}-{arm}" / "fixture"
            case.mkdir(parents=True)
            fixture(case)
            original, oracle = snapshot(case), expected(case)
            report["oracle"] = oracle
            run = {"repetition": repetition + 1, "arm": arm, "passed": False}
            try:
                if any(digest(path) != digests[name] for name, path in binaries.items()):
                    raise RuntimeError("Benchmark executable changed during the campaign")
                started = time.monotonic()
                run.update(termorcharness_sdk(termorcharnessd, sdk, claude, case, env, started) if arm == "termorcharness-sdk"
                           else native(claude, case, arm == "native-on", env, started))
                if run["model"] != MODEL:
                    raise RuntimeError(f"Model mismatch: {run['model']}")
                run["result"] = check(run["answer"], oracle)
                if snapshot(case) != original:
                    raise RuntimeError("Fixture changed")
                run["passed"] = True
            except (OSError, ValueError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as error:
                run["error"] = str(error)
                traceback.print_exc()
            finally:
                write_json(args.out, report | {"runs": report["runs"] + [run]})
                report["runs"].append(run)
            summary = f"{run['seconds']:.2f} s" if run["passed"] else run.get("error", "interrupted")
            print(f"{repetition + 1} {arm}: {'PASS' if run['passed'] else 'FAIL'} {summary}", flush=True)
    return 0 if all(run["passed"] for run in report["runs"]) else 1


if __name__ == "__main__":
    raise SystemExit(main())
