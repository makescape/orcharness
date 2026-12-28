#!/usr/bin/env python3
"""A scripted ACP agent for the Bash harness's tests: no model, no network, no account.

`acp-steps.json` next to it holds the steps of each `session/prompt`, a list of lists (the last
one again for the prompts past them):
  {"bash": "<command>"}       asks to use our `bash`, then calls it through the MCP relay
  {"delegate": {..}}          the same for `delegate`
  {"own": "<command>"}        runs it with a tool of its own, without asking
  {"ask": "<kind>"}           asks to use a tool of its own of that kind; refused, it ends its turn
  {"read": "<path>"}          tries to read that file itself, and logs what came
  {"write": "<path>"}         tries to write it
  {"sleep": s}                silence, until cancelled
  {"text": "<words>"}         words of its answer
`acp-options.json`: {"load": true} keeps its sessions, {"signed_out": true} refuses a new one.
Everything goes to `acp.log` in its home, the only place it may write.
"""
import json
import os
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.realpath(__file__))
HOME = os.environ["HOME"]
if "--version" in sys.argv:
    sys.exit(0)


def read(name, default):
    try:
        with open(os.path.join(HERE, name)) as f:
            return json.load(f)
    except OSError:
        return default


OPTIONS, SCRIPT = read("acp-options.json", {}), read("acp-steps.json", [[]])
cancelled = threading.Event()
answers, waiting = {}, {}
state = {"id": 100, "prompts": 0, "server": None}


def log(record):
    with open(os.path.join(HOME, "acp.log"), "a") as f:
        f.write(json.dumps({**record, "at": time.time()}) + "\n")


def send(message):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
    sys.stdout.flush()


def update(**fields):
    send({"method": "session/update", "params": {"sessionId": "S1", "update": fields}})


def ask(title, kind):
    """The answer to a permission request: whether it is allowed."""
    state["id"] += 1
    ident = state["id"]
    waiting[ident] = threading.Event()
    send({"id": ident, "method": "session/request_permission", "params": {
        "sessionId": "S1", "toolCall": {"toolCallId": f"c{ident}", "title": title, "kind": kind},
        "options": [{"optionId": "go", "kind": "allow_once", "name": "Allow"},
                    {"optionId": "no", "kind": "reject_once", "name": "Reject"}]}})
    waiting[ident].wait(20)
    answer = answers.get(ident)
    log({"permission": title, "answer": answer})
    return answer["outcome"].get("optionId") == "go"


def start_server(spec):
    env = {**os.environ, **{v["name"]: v["value"] for v in spec.get("env", [])}}
    process = subprocess.Popen([spec["command"], *spec["args"]], stdin=subprocess.PIPE,
                               stdout=subprocess.PIPE, text=True, env=env)
    state["server"] = process
    rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {}})
    log({"tools": [tool["name"] for tool in rpc("tools/list", {})["tools"]]})


def rpc(method, params):
    server = state["server"]
    server.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}) + "\n")
    server.stdin.flush()
    for line in server.stdout:
        message = json.loads(line)
        if message.get("id") == 1:
            return message["result"]
    raise SystemExit("the relay ended")


def call(name, arguments):
    if ask(f"obtools__{name}", "other"):
        log({"result": rpc("tools/call", {"name": name, "arguments": arguments})})


def attempt(what, act):
    try:
        log({what: act()})
    except OSError as error:
        log({what: None, "error": error.strerror})


def play(ident, steps):
    reason = "end_turn"
    for step in steps:
        if cancelled.is_set():
            reason = "cancelled"
            break
        if "bash" in step:
            call("bash", {"command": step["bash"], "description": "Scripted"})
        elif "delegate" in step:
            call("delegate", step["delegate"])
        elif "own" in step:
            tool = {"toolCallId": f"own{ident}", "title": step["own"], "kind": "execute"}
            update(sessionUpdate="tool_call", status="in_progress", **tool)
            done = subprocess.run(step["own"], shell=True, capture_output=True, text=True)
            log({"own": done.returncode, "said": done.stderr})
            update(sessionUpdate="tool_call_update", status="completed", **tool)
            cancelled.wait(5)
        elif "ask" in step:
            if not ask("Its own tool", step["ask"]):
                reason = "cancelled"
                break
        elif "read" in step:
            attempt("read", lambda: open(step["read"]).read())
        elif "write" in step:
            attempt("write", lambda: open(step["write"], "w").write("x"))
        elif "sleep" in step:
            cancelled.wait(step["sleep"])
        elif "text" in step:
            update(sessionUpdate="agent_message_chunk", content={"type": "text", "text": step["text"]})
    if cancelled.is_set():
        reason = "cancelled"
    send({"id": ident, "result": {"stopReason": reason, "usage": {
        "inputTokens": 10, "outputTokens": 5, "totalTokens": 15}}})


for line in sys.stdin:
    message = json.loads(line)
    method, ident, params = message.get("method"), message.get("id"), message.get("params") or {}
    if method is None:
        answers[ident] = message.get("result")
        if ident in waiting:
            waiting[ident].set()
    elif method == "initialize":
        send({"id": ident, "result": {"protocolVersion": 1, "agentCapabilities": {
            "loadSession": OPTIONS.get("load", False)}}})
    elif method in ("session/new", "session/load"):
        log({"opened": method, "cwd": params["cwd"], "home": sorted(os.listdir(HOME))})
        if OPTIONS.get("signed_out"):
            send({"id": ident, "error": {"code": -32000, "message": "Authentication required"}})
            continue
        for server in params["mcpServers"]:
            start_server(server)
        if method == "session/load":
            update(sessionUpdate="agent_message_chunk", content={"type": "text", "text": "an old answer"})
        send({"id": ident, "result": {"sessionId": "S1", "models": {"currentModelId": "small",
              "availableModels": [{"modelId": "small", "name": "Small"}, {"modelId": "large", "name": "Large"}]}}})
    elif method == "session/set_model":
        log({"model": params["modelId"]})
        send({"id": ident, "result": {}})
    elif method == "session/prompt":
        cancelled.clear()
        log({"prompt": params["prompt"][0]["text"]})
        steps = SCRIPT[min(state["prompts"], len(SCRIPT) - 1)]
        state["prompts"] += 1
        threading.Thread(target=play, args=(ident, steps), daemon=True).start()
    elif method == "session/cancel":
        log({"cancelled": True})
        cancelled.set()
