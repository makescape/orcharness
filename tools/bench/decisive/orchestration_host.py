"""Existing termorcharnessd JSON-lines transport and read-only durable evidence."""
import contextlib
import json
import os
from pathlib import Path
import signal
import socket
import sqlite3
import subprocess
import time

from orchestration_corpus import GATE


class RunError(Exception):
    pass


class ShutdownUncertain(RunError):
    """The daemon was not safely stopped; preserve its data and stop the campaign."""


def write_json(path, payload):
    tmp = path.with_suffix(".tmp")
    with tmp.open("w", encoding="utf-8") as out:
        json.dump(payload, out, ensure_ascii=False, indent=2, allow_nan=False)
        out.write("\n")
        out.flush()
        os.fsync(out.fileno())
    os.replace(tmp, path)


def events(data):
    path = data / "journal.sqlite3"
    if not path.exists():
        return []
    with contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=2)) as db:
        return [
            dict(seq=seq, ts=ts, task=task, turn=turn, kind=kind, payload=json.loads(payload))
            for seq, ts, task, turn, kind, payload in db.execute(
                "SELECT seq,ts_ms,task_id,turn,kind,payload FROM events ORDER BY seq"
            )
        ]


def select(rows, kind, task=None):
    return [row for row in rows if row["kind"] == kind and (task is None or row["task"] == task)]


class Rpc:
    def __init__(self, path, traffic, deadline):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            self.sock.connect(str(path))
        except BaseException:
            self.sock.close()
            raise
        self.reader = self.sock.makefile("rb")
        self.traffic = traffic
        self.deadline = deadline
        self.sequence = 0

    def call(self, method, params=None, timeout=10):
        self.sequence += 1
        request = dict(id=self.sequence, method=method, params=params)
        deadline = min(self.deadline, time.monotonic() + timeout)
        self.log("send", request)
        self.sock.settimeout(max(0.01, deadline - time.monotonic()))
        self.sock.sendall(json.dumps(request).encode() + b"\n")
        while time.monotonic() < deadline:
            self.sock.settimeout(max(0.01, deadline - time.monotonic()))
            raw = self.reader.readline(8 * 1024 * 1024)
            if not raw:
                raise RunError(f"{method}: daemon disconnected")
            reply = json.loads(raw)
            if "event" in reply:
                # Durable, untruncated task records come from SQLite; subscriptions
                # can be busy, so retain only actual request/response traffic here.
                continue
            self.log("receive", reply)
            if reply.get("id") != self.sequence:
                raise RunError(f"{method}: unexpected response id")
            if "error" in reply:
                raise RunError(f"{method}: {reply['error']}")
            return reply.get("result")
        raise RunError(f"{method}: deadline expired")

    def log(self, direction, value):
        self.traffic.write(json.dumps({"direction": direction, **value}, ensure_ascii=False) + "\n")
        self.traffic.flush()

    def close(self):
        self.reader.close()
        self.sock.close()


@contextlib.contextmanager
def daemon(binary, directory, flags, profile, deadline):
    data = directory / "d"
    data.mkdir(mode=0o700)
    short = data / "termorcharnessd.sock"
    if len(os.fsencode(short)) >= 104:
        raise RunError("Unix socket path is too long; choose a shorter campaign path under /tmp")
    settings = directory / "config"
    settings.mkdir(mode=0o700)
    env = os.environ.copy()
    env["TERMORCHARNESS_FLAGS"] = ",".join(f"{name}={'on' if enabled else 'off'}" for name, enabled in flags.items())
    env["XDG_CONFIG_HOME"] = str(settings)
    # Every job chooses one executable and one otherwise unmodified operator profile.
    if profile is not None:
        env["TERMORCHARNESS_CODEX"] = profile["codex"]
        env["CODEX_HOME"] = profile["codexHome"]
    with (directory / "daemon.log").open("wb") as log, (directory / "rpc.jsonl").open("w") as traffic:
        process = subprocess.Popen([binary, "--data", str(data)], env=env, start_new_session=True,
                                   stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
        rpc = None
        try:
            until = min(deadline, time.monotonic() + 15)
            while time.monotonic() < until:
                if process.poll() is not None:
                    raise RunError(f"termorcharnessd exited at startup ({process.returncode}); see daemon.log")
                try:
                    rpc = Rpc(short, traffic, deadline)
                    break
                except (FileNotFoundError, ConnectionRefusedError):
                    time.sleep(0.05)
            if rpc is None:
                raise RunError("termorcharnessd never opened its Unix socket")
            yield rpc, data
        finally:
            try:
                shutdown_daemon(rpc, process, directory)
            finally:
                if rpc is not None:
                    rpc.close()
            terminate(process)


def shutdown_daemon(rpc, process, directory, timeout=30):
    """Never force-kill an unconfirmed daemon: detached preparation may still write."""
    if rpc is None:
        raise ShutdownUncertain(f"daemon shutdown not confirmed (pid {process.pid}); preserve {directory}")
    until = time.monotonic() + timeout
    while True:
        rpc.deadline = until
        try:
            rpc.call("server_shutdown_for_update", timeout=3)
            return
        except (RunError, OSError, ValueError) as error:
            if "l’environnement Python se prépare" not in str(error) or time.monotonic() >= until:
                raise ShutdownUncertain(
                    f"daemon shutdown not confirmed (pid {process.pid}); preserve {directory}: {error}"
                ) from error
            time.sleep(0.1)


def terminate(process):
    if process.poll() is not None:
        return
    try:
        process.wait(2)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(3)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(3)


def safe_bootstrap_card(card, repo, owner):
    declarations = card.get("input", {}).get("declarations", [])
    return (
        card.get("taskId") == owner
        and card.get("kind") == "trust"
        and card.get("name") == "project"
        and card["input"].get("project") == str(repo)
        and len(declarations) == 1
        and declarations[0].get("kind") == "skill"
        and declarations[0].get("name") == "campaign-budget"
        and declarations[0].get("source") == GATE
    )


def arm_flags(arm):
    return {
        "engine.sandbox": True,
        "orchestration.pool": True,
        "plan.combine": arm in ("fixed", "revision"),
        "plan.auto-advance": arm in ("fixed", "revision"),
        "plan.revision": arm == "revision",
        "orchestration.mail": False,
        "orchestration.wake": False,
        "orchestration.schedule-proposals": False,
        "orchestration.systems": False,
        "orchestration.cross-project": False,
        "schedules": False,
        "kernel.rlm": False,
        "runtime.verify": False,
        "runtime.context": False,
        "quota.fallback": False,
    }


def check_host(rpc):
    status = rpc.call("harness_status")
    if not status["available"]:
        raise RunError(f"termorcharness unavailable: {status.get('reason')}")
    if status.get("sandbox") in (None, "host", "container") or status.get("engineSandbox") is not True:
        raise RunError("Native sandbox with engine isolation is required")
    if any((status.get(key) or 0) < 1 for key in ("poolProtocol", "planControlProtocol", "reviewProtocol")):
        raise RunError("termorcharnessd does not report native plan control, shared budget and review protocols")
    return status


def check_profile(rpc, profile):
    program = rpc.call("harness_engine_maintenance", {"engine": "codex"}, timeout=20)
    chosen = program.get("path")
    if chosen is None or Path(chosen).resolve() != Path(profile["codex"]).resolve() or not program.get("version"):
        raise RunError("the native host did not select the exact Codex program")
    if program.get("compatibility", {}).get("status") in ("unsupported", "broken"):
        raise RunError("the native host reports this Codex program incompatible")
    instances = rpc.call("harness_provider_instances")
    instance = next((row for row in instances if row["id"] == profile["instance"] and row["driver"] == "codex"), None)
    if instance is None:
        raise RunError("The chosen Codex instance is absent from the fresh termorcharness host")
    availability = instance.get("availability", {})
    if availability.get("state") != "ready":
        raise RunError(f"The chosen Codex instance is not ready: {availability.get('reason', availability.get('state'))}")
    if instance.get("borrowed") is not True:
        raise RunError("This runner requires the explicitly chosen borrowed Codex profile in fresh host data")
    models = rpc.call("harness_models", {"engine": "codex", "instance": profile["instance"]}, timeout=35)
    model = next((row for row in models if row["id"] == profile["model"]), None)
    if model is None:
        raise RunError("The specified model is absent from the chosen instance's model list")
    if profile["effort"] not in model.get("efforts", []):
        raise RunError("The chosen model does not list the requested effort")
    compatibility = program.get("compatibility", {}).get("status")
    return {"instance": instance, "model": model,
            "program": {"version": program["version"], "compatibility": compatibility}}
