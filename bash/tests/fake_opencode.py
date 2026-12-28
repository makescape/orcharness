#!/usr/bin/env python3
"""A scripted `opencode` for the OpenCode backend's tests: no network, no account.

`run` reads its scenario from the first word of the task (stdin), calls the harness's
MCP server named in OPENCODE_CONFIG_CONTENT, and prints `--format json` events. It
writes what it saw (arguments, environment, configuration) to observed.json next to it.
Like OpenCode Zen, an `opencode/*` model refuses (`provider.free-limit`) a request
whose configuration leaves no `read` tool defined. Scenario `probe` runs the command in
probe.txt next to it, `{mcp}` replaced by the MCP server's URL. With command.txt next to it, the
command of the plain scenario is that one, asked from a session of its own that outlives an
OpenCode killed meanwhile.
"""
import json
import os
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

here = Path(__file__).resolve().parent
args = sys.argv[1:]

if args == ["--version"]:
    (here / "version-env.json").write_text(json.dumps(
        {key: os.environ.get(key) for key in ("HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME")}))
    version = here / "version.txt"
    print(version.read_text().strip() if version.exists() else "opencode v2.4.5")
    sys.exit(0)
if args[:2] == ["auth", "list"]:
    assert "--standalone" in args, args
    auth = here / "auth.json"
    print(auth.read_text() if auth.exists() else "[]")
    sys.exit(0)
if args[:1] == ["models"]:
    assert "--standalone" in args, args
    models = here / "models.txt"
    print(models.read_text() if models.exists() else
          "opencode/big-pickle\nfake/test-model\nfake/other\nnot a model")
    sys.exit(0)

assert args[:5] == ["run", "--standalone", "--format", "json", "--archived"], args


def option(name):
    return args[args.index(name) + 1] if name in args else None


config = json.loads(os.environ["OPENCODE_CONFIG_CONTENT"])
task = sys.stdin.read()
(here / "observed.json").write_text(json.dumps({
    "args": args, "cwd": os.getcwd(), "config": config, "task": task,
    "environ": {key: os.environ[key] for key in os.environ if key != "OPENCODE_CONFIG_CONTENT"},
}))
session = option("--session") or "ses_fake"
# A new session's first message opens with the harness's environment lines.
body = task.split("</environment>\n\n", 1)[-1] if task.startswith("<environment>\n") else task
scenario = (body.split() or ["bash"])[0]
if scenario == "silent":
    sys.exit(0)
model = (option("--model") or "").split("#")[0]
read_defined = any(rule["action"] == "read" and rule["effect"] == "allow"
                   for rule in config["permissions"])
if model.startswith("opencode/") and not read_defined:
    scenario = "refuse"
server = config["mcp"]["servers"]["lean"]
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
ids = iter(range(1, 1000))


def emit(kind, **fields):
    print(json.dumps({"type": kind, "timestamp": 0, "sessionID": session, **fields}), flush=True)


def mcp(method, params=None, notify=False):
    body = {"jsonrpc": "2.0", "method": method}
    if params is not None:
        body["params"] = params
    if not notify:
        body["id"] = next(ids)
    request = urllib.request.Request(server["url"], data=json.dumps(body).encode(), headers={
        **server["headers"], "Content-Type": "application/json",
        "Accept": "application/json, text/event-stream"})
    with opener.open(request) as response:
        raw = response.read()
    return json.loads(raw) if raw else None


def finish(message, reason, tokens, cost):
    emit("step_finish", part={"type": "step-finish", "messageID": message, "reason": reason,
                              "cost": cost, "tokens": tokens})


def bash(command, description):
    apart = (here / "command.txt").exists()
    if apart and os.fork():
        os.wait()
        time.sleep(120)
    if apart:
        os.setsid()
        os.close(1)
        command = (here / "command.txt").read_text()
    reply = mcp("tools/call", {"name": "bash", "arguments": {
        "command": command, "description": description}})["result"]
    text = reply["content"][0]["text"]
    with open(here / "bash-replies.jsonl", "a") as replies:
        replies.write(json.dumps(text) + "\n")
    emit("tool_use", part={"type": "tool", "tool": "lean_bash", "state": {
        "status": "error" if reply["isError"] else "completed", "output": text}})
    return reply, text


init = mcp("initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                          "clientInfo": {"name": "opencode", "version": "2.4.5"}})
assert init["result"]["capabilities"] == {"tools": {}}, init
mcp("notifications/initialized", notify=True)
tools = mcp("tools/list")["result"]["tools"]
assert [tool["name"] for tool in tools] in (["bash"], ["bash", "delegate"]), tools

# "late": the step's events come after its bash call, as OpenCode's buffered output can.
if scenario != "late":
    emit("step_start", part={"type": "step-start", "messageID": "msg_1"})
if scenario == "native":
    emit("tool_use", part={"type": "tool", "tool": "bash", "state": {"status": "completed"}})
elif scenario == "denied-read":
    # As OpenCode reports a call its permission rules refused: never executed.
    emit("tool_use", part={"type": "tool", "tool": "read", "state": {
        "status": "error", "error": "Permission denied: read"}})
elif scenario in ("refuse", "notools"):
    error = {"type": "provider.free-limit", "message": "Free usage limit reached."}
    if scenario == "notools":
        error = {"type": "provider.unsupported", "message": "This model does not support tool use."}
    emit("error", error=error)
    sys.exit(1)
elif scenario == "crash":
    sys.stderr.write("panic: fake crash\n")
    sys.stderr.flush()
    os._exit(3)
elif scenario == "hang":
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"])
    emit("text", part={"type": "text", "text": f"PIDS {os.getpid()} {child.pid}"})
    time.sleep(120)
elif scenario == "steps":
    for step in range(1, 4):
        if step > 1:
            emit("step_start", part={"type": "step-start", "messageID": f"msg_{step}"})
        finish(f"msg_{step}", "stop", {"input": 1, "output": 1}, 0)
elif scenario == "probe":
    command = (here / "probe.txt").read_text().replace("{mcp}", server["url"])
    reply, text = bash(command, "Probe the sandbox")
    finish("msg_1", "tool-calls", {"input": 10, "output": 1}, 0)
    emit("step_start", part={"type": "step-start", "messageID": "msg_2"})
    emit("text", part={"type": "text", "text": text})
    finish("msg_2", "stop", {"input": 20, "output": 1}, 0)
elif scenario == "limit":
    bash("true", "first")
    reply, text = bash("true", "second")
    emit("text", part={"type": "text", "text": f"second refused: {reply['isError']}"})
else:
    reply, text = bash("printf hi > witness.txt; cat witness.txt", "Write the witness")
    if scenario == "late":
        emit("step_start", part={"type": "step-start", "messageID": "msg_1"})
    finish("msg_1", "tool-calls",
           {"input": 100, "output": 3, "reasoning": 5, "cache": {"read": 20, "write": 7}}, 0.25)
    emit("step_start", part={"type": "step-start", "messageID": "msg_2"})
    emit("text", part={"type": "text", "text": "done: " + text.splitlines()[0]})
    finish("msg_2", "stop",
           {"input": 200, "output": 4, "reasoning": 0, "cache": {"read": 120, "write": 0}}, 0.5)
