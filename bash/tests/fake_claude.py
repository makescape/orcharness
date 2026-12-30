#!/usr/bin/env python3
"""Fake `claude -p` for the contract tests: stream-json both ways with the control
protocol of Claude Code (SDK MCP server on stdio, can_use_tool, interrupt). No model,
no network, no credential read.

orcharness-bash gives `claude` an allowlisted environment only, so the scenario comes from
`script.json` next to this file, and every message is logged to `log.jsonl` there.

script.json:
  tools         tools listed in system/init (default: `bash` and the --allowedTools list, as
                Claude Code lists the tools the lean server serves)
  auto_unavailable  `--permission-mode auto` starts in `default`, as for an account
                without that mode; system/init says which mode runs
  steps         in order, each one request to the "model" unless said otherwise:
                {"command": "..."}   2 frames of one message id (the second with the full usage),
                                     can_use_tool for mcp__lean__bash, then tools/call `bash`;
                                     in auto mode no can_use_tool, unless "classifier" is
                                     "ask" (then a denied call is not made); "block": a
                                     `permission_denied` notice, and no call; with
                                     "die_while_asked", the process dies while it asks;
                {"overlap": true}    in auto mode, two classifier questions at once, the second
                                     withdrawn (`control_cancel_request`) at once;
                                     with "input": more tool input fields (async_after);
                                     with "late": a third frame of that id after the call;
                                     `{apply:N}` in the command: the N-th `git apply` command that
                                     the harness gave so far, in an answer or a prompt;
                                     with "snapshot": log the harness journal that many
                                     seconds after the call is sent
                {"child": "..."}     a sub-agent starts and calls `bash`; nothing waits for its answer
                {"touch": "path"}    creates that file, as a runner does the stop file
                {"permission": "X"}  can_use_tool for tool X (no request)
                {"call": "X"}        tools/call of tool X on server `lean` (no request); with
                                     "input": its arguments
                {"text": "..."}      a final answer; with "slow": that many seconds between
                                     its two frames
                {"agent": {..}}           a call of its own `Agent` tool with this input: asks the
                    `PreToolUse` hooks first, then makes the worktree an `isolation` asks for in the
                    project, as Claude Code does; `agent_meanwhile` of a command: while it runs
                {"wait_interrupt": true}  wait (10 s at most) for the host's interrupt
                {"wait_steer": true} wait (10 s at most) for a message sent during the turn
                {"hang": true}       silent from here, process alive; with "ping": a
                                     `keep_alive` every that many seconds; with "snapshot":
                                     log the harness journal after that many seconds; with
                                     "started": first the `message_start` of a next request
                With --include-partial-messages, each request also streams `message_start`
                before its frames and `message_delta` after them.
                {"fail": {...}}      a failed request: a synthetic assistant message (with
                                     `error` if given), then an error result with `text` and
                                     `status` (api_error_status); with "rejected": first the
                                     `rate_limit_event` of that used-up window
                {"refuse": "M2"}     as recorded with Claude Code 2.1.336 (category
                                     reasoning_extraction): a refused request, Claude Code's retry
                                     on the same model refused too; with CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK
                                     or without CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL, then
                                     `model_refusal_no_fallback` and the error result; otherwise a
                                     `model_refusal_fallback` notice to M2 inside the retry, before its
                                     `message_delta`, and the next requests come from M2;
                                     with "final": no fallback whatever the variables (the
                                     fallback model refusing too)
  result_usage  usage of the `result` event (default: the sum of the requests)
  result_extra  more fields of the `result` event (default: none)
  model_usage   modelUsage of the `result` event (default: the model, with the result's input)
  hang_init     never answer `initialize`
  deaf          answer `initialize` (no MCP handshake), then never read stdin again
  no_init       never send `system/init`
  ignore_max_turns  make requests past --max-turns (default: stop before, error_max_turns)
  steps2        the steps of every later user message of the process, and of every message of a
                resumed one (--resume) (default: none)
  steps_next    the steps of the first message of every later process of the trial (default: steps)
  steer         what becomes of a message sent during a turn (`priority: next`): "fold" (default), the
                turn reads it, and its result names it; "queue": the turn ends without it, says that
                one waits, and answers it in a turn of its own (`steps_steer`); "race": the same,
                but its result says that none waits, read too late; "lost": as "race", and nothing
                follows; "old": a Claude Code whose results name no message

  auth          what `auth status` says (default: signed in, no more)
  account       what the answer to `initialize` says of the login (default: a subscription)
  managed_mcp   quit at once, as Claude Code does on a machine with a `managed-mcp.json`

system/init and the result carry the --session-id or --resume value as session_id (default S1).
With --fork-session, --resume names a file: the session of --session-id starts from it, logged as
{"forked": file, "history": [its user messages]}, or the process ends as Claude Code does when a
conversation is not there (`unloadable`, a file next to this one, makes every one so).

The system prompt of --system-prompt-file is logged as {"system": ...}.
"""

import json
import os
import re
import sys
import threading
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = json.load(open(os.path.join(HERE, "script.json")))
LOG = os.path.join(HERE, "log.jsonl")
lock = threading.Lock()
waiting = {}
interrupted = threading.Event()
totals = {"input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 0,
          "cache_creation_input_tokens": 0}
requests = [0]
ARGV = sys.argv[1:]
# The model asked for: what Claude Code reports when it does not fall back.
MODEL = ARGV[ARGV.index("--model") + 1] if "--model" in ARGV else "claude-fake"
# The model answering now, and the tokens of each model that answered (modelUsage keys).
model = [MODEL]
per_model = {}
MAX_TURNS = int(ARGV[ARGV.index("--max-turns") + 1]) if "--max-turns" in ARGV else None
# As Claude Code: `auto` falls back to `default` where the account has no such mode.
MODE = ARGV[ARGV.index("--permission-mode") + 1] if "--permission-mode" in ARGV else "default"
if MODE == "auto" and SCRIPT.get("auto_unavailable"):
    MODE = "default"
ALLOWED = ARGV[ARGV.index("--allowedTools") + 1].split(",") if "--allowedTools" in ARGV else []
# The tools the lean server serves, allowed or not: `bash` always.
SERVED = ["mcp__lean__bash"] + [tool for tool in ALLOWED if tool != "mcp__lean__bash"]
SESSION = next((ARGV[i + 1] for i, a in enumerate(ARGV) if a in ("--session-id", "--resume")), "S1")
prompts = [0]
children = []
hooks = {}
STEER = SCRIPT.get("steer", "fold")
# The messages sent during a turn: (uuid, text), those no turn has read yet, and that one came.
queued = []
steered = threading.Event()
# The messages the turn has read, by uuid.
read = []
# What the model was told to run to integrate a sub-agent's copy.
applies = []


def process_number():
    """1 for the trial's first process, then 2, 3..."""
    path = os.path.join(HERE, "processes")
    n = int(open(path).read()) + 1 if os.path.exists(path) else 1
    open(path, "w").write(str(n))
    return n


TITLE = "--output-format" in ARGV and ARGV[ARGV.index("--output-format") + 1] == "json"
PROCESS = 0 if TITLE else process_number()


if ARGV[:2] == ["auth", "status"]:
    print(json.dumps(SCRIPT.get("auth", {"loggedIn": True})))
    sys.exit(0)
if "-p" in ARGV:
    with open(os.path.join(HERE, "seen.jsonl"), "a") as f:
        f.write(json.dumps({"args": ARGV, "config_dir": os.environ.get("CLAUDE_CONFIG_DIR")}) + "\n")


def log(entry):
    with lock, open(LOG, "a") as f:
        f.write(json.dumps(entry) + "\n")


def send(message):
    with lock:
        sys.stdout.write(json.dumps(message) + "\n")
        sys.stdout.flush()


def ask(request):
    """CLI -> host control request; blocks until the host answers."""
    request_id = str(uuid.uuid4())
    event = threading.Event()
    waiting[request_id] = [event, None]
    send({"type": "control_request", "request_id": request_id, "request": request})
    event.wait()
    return waiting.pop(request_id)[1]


def mcp(message):
    return ask({"subtype": "mcp_message", "server_name": "lean", "message": message})


PARTIAL = "--include-partial-messages" in ARGV


def request_usage(n):
    return {"input_tokens": 3, "cache_read_input_tokens": 100 * n, "cache_creation_input_tokens": 50,
            "cache_creation": {"ephemeral_5m_input_tokens": 50, "ephemeral_1h_input_tokens": 0}}


def stream(event):
    send({"type": "stream_event", "uuid": str(uuid.uuid4()), "session_id": "S1", "parent_tool_use_id": None,
          "event": event})


def message_start(n):
    """With --include-partial-messages: the request as the API opens it, before any block."""
    if PARTIAL:
        stream({"type": "message_start", "message": {
            "id": f"msg{n}", "model": model[0], "role": "assistant", "content": [], "stop_reason": None,
            "usage": {**request_usage(n), "output_tokens": 1}}})


def assistant(content, output, slow=0):
    """One request, repeated on two frames as Claude Code does; the usage grows. With
    --include-partial-messages, between `message_start` and `message_delta`, as Claude Code
    sends them."""
    requests[0] += 1
    n = requests[0]
    usage = request_usage(n)
    message_start(n)
    for i, out in enumerate((1, output)):
        if i:
            threading.Event().wait(slow)
        frame = {"id": f"msg{n}", "model": model[0], "role": "assistant",
                 "content": content if i else [{"type": "thinking", "thinking": "..."}],
                 "stop_reason": None if i == 0 else "tool_use", "usage": {**usage, "output_tokens": out}}
        send({"type": "assistant", "parent_tool_use_id": None, "session_id": "S1", "message": frame})
    if PARTIAL:
        stream({"type": "message_delta", "delta": {"stop_reason": frame["stop_reason"]},
                "usage": {"output_tokens": output}})
        stream({"type": "message_stop"})
    count(usage, output)
    return frame


def count(usage, output):
    mine = per_model.setdefault(model[0], {})
    for key in totals:
        n = usage.get(key, output if key == "output_tokens" else 0)
        totals[key] += n
        camel = "".join(w.capitalize() for w in key.split("_"))
        camel = camel[0].lower() + camel[1:]
        mine[camel] = mine.get(camel, 0) + n


def refuse(fallback, final=False):
    """The refused request and Claude Code's retry. True when Claude Code falls back."""
    falls_back = (not final and "CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK" not in os.environ
                  and os.environ.get("CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL") == "1")
    details = {"type": "refusal", "category": "reasoning_extraction", "explanation": "blocked"}
    for attempt in (1, 2):
        requests[0] += 1
        n = requests[0]
        message_start(n)
        if attempt == 2 and falls_back:
            send({"type": "system", "subtype": "model_refusal_fallback", "trigger": "refusal",
                  "direction": "retry", "scope": "session", "original_model": model[0],
                  "fallback_model": fallback, "request_id": f"req{n}",
                  "api_refusal_category": "reasoning_extraction", "session_id": SESSION,
                  "uuid": str(uuid.uuid4())})
        stream({"type": "message_delta", "usage": {"output_tokens": 30},
                "delta": {"stop_reason": "refusal", "stop_sequence": None, "stop_details": details}})
        stream({"type": "message_stop"})
        count(request_usage(n), 30)
    if falls_back:
        model[0] = fallback
        return True
    send({"type": "system", "subtype": "model_refusal_no_fallback", "original_model": model[0],
          "request_id": f"req{requests[0]}", "api_refusal_category": "reasoning_extraction",
          "session_id": SESSION, "uuid": str(uuid.uuid4())})
    result("success", is_error=True,
           result="API Error: the model's safeguards flagged this message. Details: [reasoning_extraction]")
    return False


def late(frame, text, output):
    """A frame of the same request sent after its tool call: more text, final usage."""
    totals["output_tokens"] += output - frame["usage"]["output_tokens"]
    frame = {**frame, "content": [{"type": "text", "text": text}],
             "usage": {**frame["usage"], "output_tokens": output}}
    send({"type": "assistant", "parent_tool_use_id": None, "session_id": "S1", "message": frame})


def snapshot_later(seconds):
    """The harness journal (next to this directory) in that many seconds."""
    journal = os.path.join(HERE, "..", "journal.jsonl")
    threading.Timer(seconds, lambda: log({"snapshot": open(journal).read()})).start()


def call(name, arguments):
    answer = mcp({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
                  "params": {"name": name, "arguments": arguments}})
    reply = answer["response"]["mcp_response"]
    log({"tool_answer": reply})
    for block in reply["result"]["content"]:
        applies.extend(re.findall(r"`((?:GIT_CEILING_DIRECTORIES=\S+ )?git apply [^`]+)`", block.get("text", "")))


def agent(given):
    """As Claude Code 2.1.358: the hooks that match `Agent`, then the call."""
    for matcher in hooks.get("PreToolUse", []):
        if re.fullmatch(matcher.get("matcher") or ".*", "Agent"):
            for callback in matcher["hookCallbackIds"]:
                answer = ask({"subtype": "hook_callback", "callback_id": callback, "tool_use_id": "ta",
                              "input": {"hook_event_name": "PreToolUse", "tool_name": "Agent", "tool_input": given}})
                answer = answer["response"]
                log({"hook_answer": answer})
                if answer.get("hookSpecificOutput", {}).get("permissionDecision") == "deny":
                    return
    if given.get("isolation") == "worktree":
        import subprocess
        subprocess.run(["git", "worktree", "add", "-q", "-b", "worktree-agent-1", ".claude/worktrees/agent-1"], check=True)
    log({"agent_ran": given})


def start_child(command):
    """As Claude Code 2.1.356: the task told, the child's message, then its call by `tool_use` id."""
    kid = f"kid{len(children)}"
    children.append(kid)
    arguments = {"command": command, "description": "child"}
    send({"type": "system", "subtype": "task_started", "task_type": "local_agent", "tool_use_id": kid,
          "description": kid, "session_id": SESSION})
    send({"type": "assistant", "parent_tool_use_id": kid, "session_id": SESSION, "message": {
        "id": f"msg-{kid}", "model": "claude-kid", "role": "assistant",
        "usage": {"input_tokens": 11, "output_tokens": 7},
        "content": [{"type": "tool_use", "id": f"call-{kid}", "name": "mcp__lean__bash", "input": arguments}]}})
    request = {"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {
        "name": "bash", "arguments": arguments, "_meta": {"claudecode/toolUseId": f"call-{kid}"}}}
    threading.Thread(target=lambda: log({"child_answer": mcp(request)}), daemon=True).start()


def echoes():
    """As Claude Code 2.1.346: the messages a result answers, and how many wait."""
    if not read or STEER == "old":
        return {}
    if STEER == "fold":
        while queued:
            read.append(queued.pop(0)[0])
    waits = len(queued) if STEER == "queue" else 0
    return {"user_message_uuid": read[-1], "user_message_uuids": list(read), "queued_turn_count": waits}


def result(subtype="success", **extra):
    usage = SCRIPT.get("result_usage", totals)
    extra = {**echoes(), **extra}
    send({"type": "result", "subtype": subtype, "is_error": subtype != "success", "session_id": SESSION,
          "num_turns": requests[0], "total_cost_usd": 0.01, "usage": usage,
          "modelUsage": SCRIPT.get("model_usage", per_model if len(per_model) > 1
                                   else {MODEL: {"inputTokens": usage["input_tokens"]}}),
          "permission_denials": [],
          **SCRIPT.get("result_extra", {}), **extra})


def turn(prompt, message):
    """A broken scenario ends the process: the test fails instead of waiting."""
    try:
        read[:] = [message] if message else []
        play(prompt)
        while queued and STEER in ("queue", "race"):
            message, text = queued.pop(0)
            interrupted.clear()
            read[:] = [message]
            play(text, SCRIPT.get("steps_steer", []))
    except Exception as e:  # noqa: BLE001
        log({"fake_error": repr(e)})
        os._exit(1)


if "--fork-session" in ARGV:
    SOURCE = ARGV[ARGV.index("--resume") + 1]
    if os.path.exists(os.path.join(HERE, "unloadable")):
        sys.stderr.write(f"No conversation found with session ID: {SESSION}\n")
        send({"type": "result", "subtype": "error_during_execution", "is_error": True, "num_turns": 0,
              "session_id": SESSION, "errors": [f"No conversation found with session ID: {SESSION}"]})
        sys.exit(1)
    rows = [json.loads(line) for line in open(SOURCE)]
    log({"forked": SOURCE, "session": SESSION,
         "history": [row["message"]["content"] for row in rows if row.get("type") == "user"]})


def play(prompt, steps=None):
    log({"prompt": prompt})
    applies.extend(re.findall(r"`((?:GIT_CEILING_DIRECTORIES=\S+ )?git apply [^`]+)`", prompt))
    prompts[0] += 1
    first = prompts[0] == 1 and ("--resume" not in ARGV or "--fork-session" in ARGV)
    given = steps
    steps = SCRIPT["steps"] if first else SCRIPT.get("steps2", [])
    if given is not None:
        steps = given
    if first and PROCESS > 1:
        steps = SCRIPT.get("steps_next", steps)
    if not SCRIPT.get("no_init"):
        send({"type": "system", "subtype": "init", "session_id": SESSION, "model": MODEL,
              "tools": SCRIPT.get("tools", SERVED), "apiKeySource": "none", "permissionMode": MODE,
              "mcp_servers": [{"name": "lean", "status": "connected"}], "claude_code_version": "9.9.9"})
    if SCRIPT.get("gate_main"):
        deadline = time.monotonic() + 8
        while not os.path.exists(os.path.join(HERE, "release")) and time.monotonic() < deadline:
            if interrupted.wait(0.02):
                break
    for step in steps:
        if step.get("wait_interrupt"):
            interrupted.wait(10)
        if step.get("wait_steer"):
            steered.wait(10)
        if interrupted.is_set():
            break
        # Claude Code checks --max-turns before sending the next request.
        request = "command" in step or "text" in step
        if request and MAX_TURNS is not None and requests[0] >= MAX_TURNS and not SCRIPT.get("ignore_max_turns"):
            result("error_max_turns")
            return
        if "command" in step:
            command = re.sub(r"\{apply:(\d+)\}", lambda m: applies[int(m[1]) - 1] if applies else "true", step["command"])
            arguments = {"command": command, "description": "step", **step.get("input", {})}
            frame = assistant([{"type": "tool_use", "id": "tu", "name": "mcp__lean__bash", "input": arguments}], 20)
            # Auto mode: its classifier allows the call unless the step says otherwise.
            judged = step.get("classifier", "allow") if MODE == "auto" else "ask"
            if judged == "block":
                send({"type": "system", "subtype": "permission_denied", "tool_use_id": "tu",
                      "tool_name": "mcp__lean__bash", "decision_reason_type": "classifier",
                      "message": "Auto mode blocked this action: [Destructive or Unwanted Actions]",
                      "session_id": SESSION, "uuid": str(uuid.uuid4())})
                continue
            if judged == "ask" and step.get("die_while_asked"):
                # Claude Code gone while its question waits for the user.
                send({"type": "control_request", "request_id": "asked", "request": {
                    "subtype": "can_use_tool", "tool_name": "mcp__lean__bash", "input": arguments,
                    "tool_use_id": "tu", "decision_reason": "It changes files outside the project."}})
                threading.Event().wait(0.5)
                os._exit(9)
            if judged == "ask":
                answer = ask({"subtype": "can_use_tool", "tool_name": "mcp__lean__bash", "input": arguments,
                              "tool_use_id": "tu", "decision_reason": "It changes files outside the project."})
                log({"permission_answer": answer["response"]})
                if answer["response"].get("response", {}).get("behavior") == "deny":
                    continue
            if "snapshot" in step:
                snapshot_later(step["snapshot"])
            if "agent_meanwhile" in step:
                threading.Timer(0.5, agent, [step["agent_meanwhile"]]).start()
            call("bash", arguments)
            if "late" in step:
                late(frame, step["late"], 70)
        elif "hang" in step:
            if step.get("started"):
                # The next request reached the model, then nothing: killed before its first block.
                message_start(requests[0] + 1)
            if "snapshot" in step:
                snapshot_later(step["snapshot"])
            while True:
                if "ping" in step:
                    send({"type": "keep_alive"})
                threading.Event().wait(step.get("ping", 3600))
        elif "fail" in step:
            fail = step["fail"]
            event = {"type": "assistant", "parent_tool_use_id": None, "session_id": "S1",
                     "message": {"id": "synthetic", "model": "<synthetic>", "role": "assistant",
                                 "content": [{"type": "text", "text": fail.get("text", "")}]}}
            if "error" in fail:
                event["error"] = fail["error"]
            if "rejected" in fail:
                send({"type": "rate_limit_event", "rate_limit_info": dict(fail["rejected"], status="rejected")})
            send(event)
            extra = {"api_error_status": fail["status"]} if "status" in fail else {}
            result("success", is_error=True, result=fail.get("text", ""), **extra)
            return
        elif "refuse" in step:
            if not refuse(step["refuse"], step.get("final", False)):
                return
        elif "overlap" in step:
            # Two questions at once, the second withdrawn while the first waits for the user.
            arguments = {"command": "echo overlap", "description": "step"}
            for rid in ("qa", "qb"):
                waiting[rid] = [threading.Event(), None]
            for rid, tool_use in (("qa", "ta"), ("qb", "tb")):
                send({"type": "control_request", "request_id": rid, "request": {
                    "subtype": "can_use_tool", "tool_name": "mcp__lean__bash", "input": arguments,
                    "tool_use_id": tool_use, "decision_reason": "Asked " + rid}})
            send({"type": "control_cancel_request", "request_id": "qb"})
            for rid in ("qa", "qb"):
                waiting[rid][0].wait(30)
                log({"overlap_answer": rid, "response": waiting.pop(rid)[1]})
        elif "agent" in step:
            agent(step["agent"])
        elif "child" in step:
            start_child(step["child"])
        elif "touch" in step:
            threading.Event().wait(1)
            open(step["touch"], "w").close()
        elif "permission" in step:
            answer = ask({"subtype": "can_use_tool", "tool_name": step["permission"], "input": {},
                          "tool_use_id": "tx"})
            log({"permission_answer": answer["response"]})
        elif "call" in step:
            call(step["call"], step.get("input", {"command": "touch other-tool-ran"}))
        elif "text" in step:
            assistant([{"type": "text", "text": step["text"]}], 5, step.get("slow", 0))
    result("error_during_execution" if interrupted.is_set() else "success")


def on_request(request_id, request):
    if request["subtype"] == "initialize":
        log({"initialize": request})
        hooks.update(request.get("hooks") or {})
        if SCRIPT.get("hang_init"):
            return
        if request.get("sdkMcpServers"):
            log({"mcp_initialize": mcp({"jsonrpc": "2.0", "id": 0, "method": "initialize",
                                        "params": {"protocolVersion": "2025-11-25"}})})
    said = {}
    if request["subtype"] == "initialize":
        said["account"] = SCRIPT.get("account", {"apiProvider": "firstParty", "tokenSource": "claude.ai"})
    send({"type": "control_response", "response": {"subtype": "success", "request_id": request_id,
                                                   "response": said}})
    if request["subtype"] == "initialize" and request.get("sdkMcpServers"):
        mcp({"jsonrpc": "2.0", "method": "notifications/initialized"})
        log({"tools_list": mcp({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})})


def main():
    if SCRIPT.get("managed_mcp"):
        sys.stderr.write("You cannot dynamically configure MCP servers when an enterprise MCP "
                         "config is present\n")
        sys.exit(1)
    log({"argv": ARGV, "env": dict(os.environ), "cwd": os.getcwd()})
    if "--system-prompt-file" in ARGV:
        with open(ARGV[ARGV.index("--system-prompt-file") + 1]) as f:
            log({"system": f.read()})
    for line in sys.stdin:
        message = json.loads(line)
        log({"received": message})
        if message["type"] == "control_response":
            slot = waiting.get(message["response"]["request_id"])
            if slot:
                slot[1] = message["response"]
                slot[0].set()
        elif message["type"] == "control_request" and SCRIPT.get("deaf"):
            send({"type": "control_response", "response": {"subtype": "success",
                                                           "request_id": message["request_id"], "response": {}}})
            log({"deaf": True})
            threading.Event().wait()
        elif message["type"] == "control_request":
            # As it is read, before the next line: Claude Code reads its lines one after the other.
            if message["request"]["subtype"] == "interrupt":
                log({"interrupt": True})
                if message["request"].get("cancel_queued"):
                    log({"cancelled": len(queued)})
                    queued.clear()
                interrupted.set()
            threading.Thread(target=on_request, args=(message["request_id"], message["request"]),
                             daemon=True).start()
        elif message["type"] == "user":
            text = "\n".join(b["text"] for b in message["message"]["content"])
            if message.get("priority") == "next":
                queued.append((message["uuid"], text))
                steered.set()
                continue
            interrupted.clear()
            threading.Thread(target=turn, args=(text, message.get("uuid")), daemon=True).start()
    log({"stdin_closed": True})
    os._exit(0)


if __name__ == "__main__":
    if TITLE:
        log({"title_prompt": sys.stdin.read(), "argv": ARGV, "pid": os.getpid(),
             "automatic_memory_disabled": os.environ.get("CLAUDE_CODE_DISABLE_AUTO_MEMORY") == "1",
             "native_rules_disabled": os.environ.get("CLAUDE_CODE_DISABLE_CLAUDE_MDS") == "1",
             "empty_cwd": not os.listdir(), "account_home": os.environ.get("CLAUDE_CONFIG_DIR")})
        if SCRIPT["title"] == "hang":
            threading.Event().wait()
        print(json.dumps({"type": "result", "subtype": "success",
                          "is_error": SCRIPT["title"] == "fail", "result": '“Réparer les titres.”',
                          "stop_reason": "end_turn", "total_cost_usd": 0.001,
                          "usage": {"input_tokens": 20, "output_tokens": 5}}))
    else:
        main()
