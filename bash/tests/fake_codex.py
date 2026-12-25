#!/usr/bin/env python3
"""A scripted `codex` for the Codex backend's tests: no network, no account.

`debug models` prints a one-model catalog; `app-server` answers the JSON-RPC calls the
harness makes and, on `turn/start`, plays the steps of `scenario.json` next to it:
  {"usage": {"inputTokens": .., "cachedInputTokens": .., "outputTokens": .., "totalTokens": ..}}
      `thread/tokenUsage/updated` with that running `total` (`last`: `"last"` if given);
  {"bash": "<command>"}  a dynamic `bash` call, waits for its result;
  {"view_media": "<path>"}  a dynamic `view_media` call, waits for its result;
  {"delegate": {..}}  a dynamic `delegate` call with these arguments, waits for its result;
  {"native": "<item type>"}  `item/started` of a Codex tool of its own;
  {"ticks": n, "every": s}  n `item/agentMessage/delta` notifications, s seconds apart;
  {"sleep": s}  silence;
  {"frames": [..]}  these notifications and calls as they are, one after the other;
  {"await": n}  waits for the answers of n of those calls;
  {"answer": "<text>"}  the final message, then `turn/completed`.
`features list` names the feature that hands our tools to a sub-agent.
Everything it receives or sends to the model is appended to `codex.log` (JSON lines).
"""
import json
import sys
import time
from pathlib import Path

here = Path(__file__).resolve().parent
args = sys.argv[1:]


def log(record):
    with open(here / "codex.log", "a") as f:
        f.write(json.dumps(record) + "\n")


if args[:2] == ["debug", "models"]:
    print(json.dumps({"models": [{"slug": "gpt-fake", "base_instructions": "B" * 1234,
                                  "tool_mode": "native", "apply_patch_tool_type": "freeform",
                                  "multi_agent_version": "v2"}]}))
    sys.exit(0)
if args[:2] == ["features", "list"]:
    print("multi_agent_v2_dynamic_tools   under development  false")
    sys.exit(0)
assert args[:1] == ["app-server"], args
log({"argv": args})


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)


def wait_for(request_id):
    """Messages until the answer to our request `request_id`; calls meanwhile are answered."""
    while True:
        message = read()
        if message.get("id") == request_id and "method" not in message:
            return message
        answer(message)


thread, turn = "thr_fake", "turn_fake"


def play():
    steps = json.loads((here / "scenario.json").read_text())
    calls = 0
    for step in steps:
        if "usage" in step:
            usage = {"total": step["usage"], "last": step.get("last", step["usage"]),
                     "modelContextWindow": 272000}
            send({"method": "thread/tokenUsage/updated",
                  "params": {"threadId": thread, "turnId": turn, "tokenUsage": usage}})
        elif "bash" in step or "view_media" in step or "delegate" in step:
            calls += 1
            tool = next(tool for tool in ("bash", "view_media", "delegate") if tool in step)
            arguments = {"bash": lambda: {"command": step["bash"], "description": "Scripted"},
                         "view_media": lambda: {"path": step["view_media"]},
                         "delegate": lambda: step["delegate"]}[tool]()
            request_id = f"srv-{calls}"
            send({"id": request_id, "method": "item/tool/call", "params": {
                "threadId": thread, "turnId": turn, "callId": f"call-{calls}", "tool": tool,
                "arguments": arguments}})
            log({"tool_result": wait_for(request_id)["result"]})
        elif "native" in step:
            send({"method": "item/started", "params": {"threadId": thread, "turnId": turn,
                  "item": {"type": step["native"], "id": "item-native"}}})
        elif "ticks" in step:
            for _ in range(step["ticks"]):
                send({"method": "item/agentMessage/delta",
                      "params": {"threadId": thread, "turnId": turn, "delta": "."}})
                time.sleep(step["every"])
        elif "frames" in step:
            for frame in step["frames"]:
                send(frame)
        elif "await" in step:
            for _ in range(step["await"]):
                reply = read()
                log({"child_result": reply["id"], "result": reply.get("result")})
        elif "sleep" in step:
            time.sleep(step["sleep"])
        elif "answer" in step:
            send({"method": "item/completed", "params": {"threadId": thread, "turnId": turn,
                  "item": {"type": "agentMessage", "id": "item-answer", "text": step["answer"]}}})
            send({"method": "turn/completed", "params": {"threadId": thread,
                  "turn": {"id": turn, "status": "completed"}}})


def answer(message):
    method, request_id = message.get("method"), message.get("id")
    if request_id is None:
        return
    params = message.get("params") or {}
    if method == "initialize":
        send({"id": request_id, "result": {"userAgent": "fake"}})
    elif method == "config/read":
        send({"id": request_id, "result": {"config": {"mcp_servers": {}}}})
    elif method == "account/read":
        send({"id": request_id, "result": {"account": {"type": "chatgpt"}}})
    elif method in ("thread/start", "thread/resume"):
        log({"thread": method, "config": params.get("config"),
             "tools": [tool["name"] for tool in params.get("dynamicTools", [])]})
        send({"id": request_id, "result": {"thread": {"id": thread}, "model": "gpt-fake"}})
    elif method == "turn/start":
        log({"input": params["input"]})
        send({"id": request_id, "result": {"turn": {"id": turn}}})
        play()
    elif method == "turn/interrupt":
        log({"interrupted": True})
        send({"id": request_id, "result": {}})
    else:
        send({"id": request_id, "error": {"code": -32601, "message": method}})


while True:
    answer(read())
