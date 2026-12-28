"""Fake Claude Code CLI for tests: `auth status --json` and `-p` in stream-json
with the control protocol of 2.1.312 (SDK MCP server on stdio, can_use_tool).
Every client message is logged to FAKE_LOG.

FAKE_SIGNED_IN=1   auth status reports a Claude subscription
FAKE_TOOLS=a,b     tools listed in system/init (default: mcp__kernel__run_code)
FAKE_TURN=tool     turn: a permission request, one run_code call, a reply
FAKE_TURN=queue_survives  an older CLI keeps a stopped prompt until the next input
FAKE_TURN=web_search  WebSearch and a JSON list
FAKE_TURN=auto_prompt  ask the host about run_code before invoking MCP
FAKE_TURN=sdk_auto_prompt  as auto_prompt, with a text-only turn in Plan
FAKE_TURN=auto_classifier  deny run_code before can_use_tool, then verify the recovery prompt
FAKE_TURN=native   turn: Claude's own Bash tool and its result, a reply
FAKE_TURN=auth     turn fails as signed out
FAKE_TURN=text     turn: a text reply, nothing else
FAKE_TURN=hang     turn never completes (timeout test)
interrupt          like Claude Code: answered with `still_queued`, and a running turn
                   ends at once with an `error_during_execution` result
FAKE_TURN=crash    the process dies during the turn (code 3, a secret on stderr)
FAKE_TURN=exit     the process ends cleanly during the turn (code 0, nothing said)
FAKE_TURN=cut_once the first turn ends on the output-token limit, later ones as `tool`
FAKE_TURN=cut_always every turn ends on the output-token limit
FAKE_TURN=refusal  every turn ends on a safeguards refusal
FAKE_TURN=stall_once the first turn's request never answers (until interrupted), later ones as `tool`
FAKE_TURN=ping_once as stall_once, but the stalled stream continues to send pings
FAKE_TURN=reasoning_cut_once the first response hits the output-token limit with thinking text omitted
                   and no text or tool block; the retry hangs until interrupted; later turns as `tool`
FAKE_TURN=reasoning_cut_with_marker as reasoning_cut_once, with thinking text visible in the stream
FAKE_TURN=reasoning_cut_always every prompt is cut while reasoning
FAKE_TURN=reasoning_resumable one resumable cut, followed by a resumed tool call in the same prompt
FAKE_TURN=reasoning_resumable_limit four resumable cuts in one prompt, then one on each follow-up prompt
FAKE_CUT_FOLLOWUP=text answer the continuation with text instead of a cell
FAKE_TURN=tools    FAKE_CALLS run_code calls in a row (default 1; code FAKE_CODE, else a print), the text
                   of each answer's content blocks logged, then a reply
FAKE_TURN=cut_tool  the first FAKE_CUTS prompts (default 1) stream a response cut by the output limit
                   while it writes a run_code call's arguments, and fail as Claude Code reports it;
                   later prompts as `tool`; counted in `<FAKE_LOG>.cuts`, across processes
FAKE_TURN=reasoning_retry_tool the retry issues MCP and permission requests during interruption
FAKE_TURN=reasoning_stream_usage only the stream carries the full output count
FAKE_STREAMED=1    the `tool` turn's two requests are streamed: frames carry the usage of the
                   start, `message_delta` the whole output (24464, then 7)
FAKE_TURN=stall_success / stall_auth / stall_503 a natural result (a success, signed out, a 503) arrives
                   before the interrupt receipt
FAKE_TURN=refusal_fallback  the model refuses, Claude Code switches model, then the turn goes on as `tool`
FAKE_TURN=compaction  Claude Code compacts its context once, fails a second time, then the turn goes on as `tool`
FAKE_TURN=started_hang  the model starts answering (a text frame), then nothing more
FAKE_TURN=late_start_hang  silent for 1.5 s, then the text frame, then nothing more
FAKE_TURN=stream   the model writes a text delta every 0.1 s for FAKE_FOR seconds (default 2.5),
                   then its answer and the result
FAKE_TURN=stream_then_silent  as stream, then nothing more (until interrupted)
FAKE_TURN=noise    for FAKE_FOR seconds, every 0.05 s, frames that are not the model producing
                   (API pings, keep_alive, a status, a sub-agent's text, a main-thread block stop
                   and empty text delta), then nothing more
FAKE_TURN=other_session  for FAKE_FOR seconds, every 0.1 s, a main-thread text delta of another
                   session (`S2`, no prompt echo), then nothing more
FAKE_TURN=reasoning_cut_late  thinking deltas every 0.1 s for FAKE_FOR seconds, then a cut by the
                   output limit before any answer; the retry hangs until interrupted
FAKE_TURN=api_retry  for FAKE_FOR seconds (default 2.5), an `api_retry` every 0.3 s (529, overloaded) and
                   nothing else, then the turn goes on as `tool`
FAKE_MODE_DELAY=s  `set_permission_mode` is applied at once, then answered s seconds late
FAKE_INIT_DELAY=s  `initialize` is answered s seconds late (a cold start), after its MCP handshake
FAKE_LATE=s        the interrupted turn's last answer (no prompt echo) and its aborted result come s
                   seconds after the interrupt's receipt
FAKE_RESUMED=1     prompts after the first get no system/init and start with an answer without echo, as a
                   resumed session's may
FAKE_INTERRUPT_ERROR=s  `interrupt` answered with an error (as the bridge when `session.interrupt()` fails),
                   then the running turn ends naturally s seconds later
FAKE_INTERRUPT_IGNORE=1  `interrupt` never answered, and the running turn never ends
FAKE_ABORT_OUTPUT=n  output tokens the aborted result of an interrupt reports (default 0)
FAKE_MODE_FAIL=1   the first `set_permission_mode` is answered with an error
FAKE_ABORT_DELAY=s  the aborted result of an interrupt comes s seconds after its receipt
FAKE_LIFETIME=s    the process exits by itself after s seconds, whatever the client waits for
FAKE_CLAUDE_VERSION=x  version announced in system/init
FAKE_REFUSE_EFFORT=1  `apply_flag_settings` that sets an effort is refused (other controls succeed)
FAKE_SDK_VERSION, FAKE_SDK_PROTOCOL  identify a scripted SDK bridge
FAKE_REFUSE_COLD_EFFORT=1  the SDK refuses the effort passed at startup, in its initialize reply
FAKE_REPORTED_EFFORT=high the effective effort reported in system/init
FAKE_CODE=...      code of the run_code call (default: an addition)
FAKE_KILL_PID=pid  on `initialize`, the session's transcript gets a line, then that process (the
                   host) is killed: a crash before the first prompt was sent
FAKE_RESUME_FAIL=1 `--resume` ends at once as Claude Code does for a session it does not have,
                   even when its transcript exists

Sessions, as Claude Code keeps them: without `--no-session-persistence`, the session
(`--session-id`, else `S1`) is a transcript `$CLAUDE_CONFIG_DIR/projects/<cwd key>/<id>.jsonl`
holding each prompt and the running cost. `--resume <id>` goes on in it: its prompts are logged
(`resumed`) and its cost goes on from its total, as Claude Code's `total_cost_usd` does; without
it, the process ends at once (`No conversation found with session ID`), and `--session-id` of a
transcript that exists ends it too (`already in use`). Loading a session writes in it at once, as
2.1.358 does, before any prompt.
`--resume <file.jsonl>` with a session of its own (`--fork-session`, or the bridge) reads that file,
Claude Code's own rows included, and starts the session from it (`forked`): the file is never written.
FAKE_ORG=id        the organization `auth status` names, as `session-owner` rows do
FAKE_CLI_HOME=dir  stands for `~/.claude` when no CLAUDE_CONFIG_DIR is given (the CLI's own login)
"""
import json
import os
from pathlib import Path
import re
import sys
import threading
import time
import uuid

LOG = os.environ["FAKE_LOG"]
SESSION = "S1"
TRANSCRIPT = None
lock = threading.Lock()
waiting = {}
# A turn runs from the user message to its result; `interrupt` ends it.
turn_lock = threading.Lock()
running = threading.Event()
interrupted = threading.Event()
permission_mode = "default"
cut_done = False
stall_done = False
reasoning_cut_done = False
prompt_id = None
queued_prompt = None
queued_once = False
# Messages the SDK added to the running turn (`priority: next`) that the model did not read,
# and the ids of those it read in this turn.
steered = []
steers_read = []
mode_failed = [False]
REASONING = "PLAN-7: route the nets along the west corridor, then verify clearance."


class Interrupted(Exception):
    """The turn was interrupted while it waited for the host."""


def log(entry):
    with lock, open(LOG, "a") as f:
        f.write(json.dumps(entry) + "\n")


def send(message):
    with lock:
        sys.stdout.write(json.dumps(message) + "\n")
        sys.stdout.flush()


def ask(request, observe_interrupt=True):
    """CLI → host control request; blocks until the host answers."""
    request_id = str(uuid.uuid4())
    event = threading.Event()
    waiting[request_id] = [event, None]
    send({"type": "control_request", "request_id": request_id, "request": request})
    for _ in range(600):
        if event.wait(0.05):
            return waiting.pop(request_id)[1]
        if observe_interrupt and interrupted.is_set():
            waiting.pop(request_id, None)
            raise Interrupted
    raise SystemExit(f"no answer to {request['subtype']}")


def mcp(message):
    return ask({"subtype": "mcp_message", "server_name": "kernel", "message": message})


def mcp_initialize():
    """Claude Code's MCP handshake with the kernel server. A refusal ends the fake at once, as a
    Claude Code without its kernel tools could not work: no test passes on a failed handshake."""
    reply = mcp({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "fake-claude", "version": os.environ.get("FAKE_CLAUDE_VERSION", "0.0.0")}}})
    response = reply.get("response", {}).get("mcp_response", {})
    result = response.get("result")
    if (reply.get("subtype") != "success" or "error" in response
            or not isinstance(result, dict)
            or not isinstance(result.get("protocolVersion"), str)
            or not isinstance(result.get("capabilities"), dict)
            or not isinstance(result.get("serverInfo"), dict)
            or not isinstance(result["serverInfo"].get("name"), str)
            or not isinstance(result["serverInfo"].get("version"), str)):
        sys.stderr.write(f"fake claude: MCP initialize refused: {json.dumps(reply)}\n")
        sys.stderr.flush()
        os._exit(3)
    return reply


requests = [0]


def request(read, write):
    # One API request: Claude Code repeats its id and usage on every content block.
    requests[0] += 1
    return {"id": f"msg{requests[0]}", "usage": {"input_tokens": 2, "cache_creation_input_tokens": write,
                                                  "cache_read_input_tokens": read, "output_tokens": 3}}


def assistant(content, error=None, api=None, resumed=False):
    if interrupted.is_set():
        raise Interrupted
    message = {"type": "assistant", "parent_tool_use_id": None, "session_id": SESSION,
               "message": {"role": "assistant", "content": content, **(api or {})}}
    if error:
        message["error"] = error
    if resumed:
        message["resumed_from_incomplete_thinking"] = True
    send(message)


def streamed(api, blocks, output):
    """One request as Claude Code streams it with partial messages: its start, one frame per
    content block with the usage of the start, then its whole output in `message_delta`."""
    def event(e):
        send({"type": "stream_event", "event": e, "parent_tool_use_id": None, "session_id": SESSION,
              "uuid": str(uuid.uuid4())})

    event({"type": "message_start", "message": {**api, "model": "claude-fake", "role": "assistant",
                                                "content": []}})
    for block in blocks:
        assistant([block], api={**api, "model": "claude-fake"})
    event({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": output}})
    event({"type": "message_stop"})


def reasoning_cut(api, reasoning="", resumable=None, assistant_output=128000):
    def event(e):
        send({"type": "stream_event", "event": e, "parent_tool_use_id": None, "session_id": SESSION,
              "uuid": str(uuid.uuid4())})

    event({"type": "message_start", "message": {**api, "role": "assistant", "content": []}})
    event({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}})
    if reasoning:
        event({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": reasoning}})
    event({"type": "content_block_stop", "index": 0})
    delta = {"type": "message_delta", "delta": {"stop_reason": "max_tokens"}, "usage": {"output_tokens": 128000}}
    if resumable == "event":
        delta["resumable"] = True
    elif resumable == "delta":
        delta["delta"]["resumable"] = True
    event(delta)
    event({"type": "message_stop"})
    assistant([{"type": "thinking", "thinking": reasoning}],
              api={**api, "usage": {**api["usage"], "output_tokens": assistant_output}})


session_cost = [0.0]


def transcript_path(session):
    home = os.environ.get("CLAUDE_CONFIG_DIR") or os.environ.get("FAKE_CLI_HOME")
    if not home:
        return None
    return os.path.join(home, "projects", re.sub(r"[^A-Za-z0-9]", "-", os.getcwd()), f"{session}.jsonl")


# What a fork starts with, written in its own transcript with its first prompt, as Claude Code does.
forked = []


def keep(entry):
    if TRANSCRIPT:
        inherited, forked[:] = list(forked), []
        for known in inherited:
            keep(known)
        os.makedirs(os.path.dirname(TRANSCRIPT), exist_ok=True)
        with lock, open(TRANSCRIPT, "a") as f:
            f.write(json.dumps(entry) + "\n")


def startup_failure(error, reason):
    """Claude Code refusing to start a session: its error, a failed result, exit 1."""
    log({"startup_failure": error})
    sys.stderr.write(error + "\n")
    send({"type": "result", "subtype": "error_during_execution", "is_error": True, "num_turns": 0,
          "session_id": SESSION, "total_cost_usd": 0, "errors": [error],
          "startup_failure_reason": reason})
    sys.exit(1)


def open_session(args):
    """The session of this process, kept as Claude Code keeps it (see the module's doc)."""
    global SESSION, TRANSCRIPT

    def value(flag):
        # Direct launches use two arguments. The Agent SDK joins them with '='.
        for index, arg in enumerate(args):
            name, joined, val = arg.partition("=")
            if name == flag:
                return val if joined else args[index + 1]
        return None

    resume = value("--resume") or value("--orcharness-sdk-resume")
    requested = value("--session-id") or value("--orcharness-sdk-session")
    fork = resume and ("--fork-session" in args or value("--orcharness-sdk-resume") and requested)
    if resume and requested and not fork:
        startup_failure("Error: --session-id can only be used with --continue or --resume if "
                        "--fork-session is also specified.", "invalid_arguments")
    SESSION = (requested or str(uuid.uuid4())) if fork else resume or requested or "S1"
    if "--no-session-persistence" in args:
        return
    TRANSCRIPT = transcript_path(SESSION)
    exists = TRANSCRIPT is not None and os.path.exists(TRANSCRIPT)
    if fork:
        if not os.path.exists(resume) or os.environ.get("FAKE_RESUME_FAIL") == "1":
            startup_failure(f"No conversation found with session ID: {SESSION}", "resume_target_not_found")
        rows = [json.loads(line) for line in open(resume)]
        history = [{"prompt": row["message"]["content"]} for row in rows if row.get("type") == "user"]
        history += [row for row in rows if "prompt" in row]
        costs = [row["totalCostUSD"] for row in rows if "totalCostUSD" in row]
        session_cost[0] = costs[-1] if costs else 0.0
        forked[:] = history
        log({"forked": resume, "session": SESSION, "history": [e["prompt"] for e in history]})
    elif resume:
        if not exists or os.environ.get("FAKE_RESUME_FAIL") == "1":
            startup_failure(f"No conversation found with session ID: {resume}", "resume_target_not_found")
        entries = [json.loads(line) for line in open(TRANSCRIPT)]
        costs = [e["cost"] for e in entries if "cost" in e]
        session_cost[0] = costs[-1] if costs else 0.0
        log({"resumed": resume, "history": [e["prompt"] for e in entries if "prompt" in e]})
        keep({"loaded": True})
    elif exists:
        startup_failure(f"Error: Session ID {SESSION} is already in use.", "session_id_in_use")


def result(is_error=False, text="done", denials=None, model_usage=None):
    with turn_lock:
        if not running.is_set():
            return  # interrupted: its result is already out
        running.clear()
        named = {"user_message_uuids": [prompt_id, *steers_read]} if steers_read else {}
        if steered:
            named["queued_turn_count"] = len(steered)
        steers_read.clear()
    # Like Claude Code: total_cost_usd is the running total of the session, 0.01 per turn here.
    session_cost[0] = round(session_cost[0] + 0.01, 6)
    keep({"cost": session_cost[0]})
    send({"type": "result", "subtype": "success", "is_error": is_error, "result": text, "session_id": SESSION,
          "user_message_uuid": prompt_id, **named,
          "permission_denials": denials or [],
          "modelUsage": model_usage,
          "num_turns": 1, "duration_ms": 5, "total_cost_usd": session_cost[0],
          "usage": {"input_tokens": 10, "cache_creation_input_tokens": 100, "cache_read_input_tokens": 1000,
                    "output_tokens": 5}})


def interrupt(cancel_queued=False):
    """Claude Code's answer to `interrupt`: the receipt (`interrupt_receipt_v1`), then the
    running turn aborted, its tools ended, and its result as `error_during_execution`."""
    with turn_lock:
        stopped = running.is_set()
        running.clear()
        if stopped:
            interrupted.set()
    log({"interrupt": "stopped" if stopped else "idle", "interrupt_at": time.monotonic()})
    if steered and cancel_queued:
        cancelled = [message["uuid"] for message in steered]
        steered.clear()
        log({"steer_cancelled": cancelled})
        return {"still_queued": [], "cancelled": cancelled}, stopped
    global queued_prompt
    if queued_prompt is not None:
        uuid = queued_prompt["uuid"]
        log({"queued_interrupt": {"uuid": uuid, "cancel": cancel_queued}})
        if cancel_queued and os.environ.get("FAKE_TURN") != "queue_survives":
            queued_prompt = None
            return {"still_queued": [], "cancelled": [uuid]}, stopped
        # A non-cancelling interrupt leaves the command queued for dispatch.
        return {"still_queued": [uuid]}, stopped
    return {"still_queued": []}, stopped


def interrupted_result():
    output = 128000 if os.environ.get("FAKE_TURN") == "reasoning_retry_tool" else int(
        os.environ.get("FAKE_ABORT_OUTPUT", "0"))
    send({"type": "result", "subtype": "error_during_execution", "is_error": True, "session_id": SESSION,
          "user_message_uuid": prompt_id, "terminal_reason": "aborted_streaming",
          "num_turns": 1, "duration_ms": 5, "total_cost_usd": session_cost[0], "errors": [],
          "usage": {"input_tokens": 0, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0,
                    "output_tokens": output}})


def prompt_text(content):
    """The text of a user message: a string, or the text blocks of a content array (its
    image blocks are only counted, as a model would not repeat their base64)."""
    if isinstance(content, str):
        return content
    log({"user_images": sum(1 for block in content if block.get("type") == "image")})
    return "\n".join(block["text"] for block in content if block.get("type") == "text")


def start_turn(prompt, user_uuid):
    global prompt_id
    prompt = prompt_text(prompt)
    keep({"prompt": prompt})
    with turn_lock:
        prompt_id = user_uuid
        interrupted.clear()
        # A crash turn vanishes without emitting a result even if the host races an interrupt
        # against the dying process between its init and its exit.
        if os.environ.get("FAKE_TURN", "tool") != "crash":
            running.set()
    try:
        run_turn(prompt)
    except Interrupted:
        return
    # What the model did not read with a tool's result gets a turn of its own.
    while steered and not running.is_set():
        with turn_lock:
            message = steered.pop(0)
            prompt_id = message["uuid"]
            interrupted.clear()
            running.set()
        log({"steer_turn": message["message"]["content"]})
        send_init(["mcp__kernel__run_code"])
        assistant([{"type": "text", "text": "Answer to the message."}])
        result()


def read_steered(tool):
    """The next request of the model, after `tool`: what the SDK added goes with it."""
    if not steered or os.environ.get("FAKE_STEER_LATE") == "1":
        return
    if interrupted.wait(0.3):
        raise Interrupted
    with turn_lock:
        read = [message["message"]["content"] for message in steered]
        steers_read.extend(message["uuid"] for message in steered)
        steered.clear()
    log({"steer_read": read, "with": tool})


prompts_seen = [0]


def run_turn(prompt):
    mode = os.environ.get("FAKE_TURN", "tool")
    web = mode == "web_search"
    tools = ["WebSearch"] if web else os.environ.get("FAKE_TOOLS", "mcp__kernel__run_code").split(",")
    prompts_seen[0] += 1
    if os.environ.get("FAKE_RESUMED") == "1" and prompts_seen[0] > 1:
        assistant([{"type": "text", "text": "Resumed answer."}], api=request(0, 0))
    else:
        send_init(tools)
    run_mode(prompt, mode, web)


def send_init(tools):
    frame = {"type": "system", "subtype": "init", "session_id": SESSION, "tools": tools,
             "model": "claude-fake", "mcp_servers": [{"name": "kernel", "status": "connected"}],
             "permissionMode": permission_mode, "capabilities": ["interrupt_receipt_v1"],
             "claude_code_version": os.environ.get("FAKE_CLAUDE_VERSION", "0.0.0")}
    if "FAKE_REPORTED_EFFORT" in os.environ:
        frame["effort"] = os.environ["FAKE_REPORTED_EFFORT"]
    send(frame)


def scripted_steering(message, mode):
    global prompt_id
    if not message.get("steer"):
        prompt_id = message["uuid"]
        send_init(["mcp__kernel__run_code"])
        return
    if mode == "steer_two":
        # Each message in a turn of its own, once both came.
        steered.append(message)
        for n, uuid in enumerate([prompt_id, *(m["uuid"] for m in steered)] if len(steered) == 2 else []):
            send({"type": "result", "session_id": SESSION, "is_error": False,
                  "user_message_uuid": uuid, "queued_turn_count": 2 - n,
                  "usage": {"output_tokens": 1}})
        return
    if mode == "steer_unnamed":
        send({"type": "result", "session_id": SESSION, "is_error": False,
              "user_message_uuids": [str(uuid.uuid4()), message["uuid"]] if steered else None,
              "usage": {"output_tokens": 1}})
        return
    first = {"type": "result", "session_id": SESSION, "user_message_uuid": prompt_id,
             "usage": {"output_tokens": 4, "cache_read_input_tokens": 2_000_000}}
    if mode == "steer_overloaded":
        send({**first, "is_error": True, "api_error_status": 529, "result": "Overloaded"})
    else:
        send({**first, "is_error": False, "queued_turn_count": 1})
        send({**first, "is_error": False, "user_message_uuid": message["uuid"],
              "usage": {"output_tokens": 3, "cache_read_input_tokens": 60_000}})


def run_mode(prompt, mode, web):
    if mode == "title_test":
        # The test releases it: the limit only ends a test that failed before.
        deadline = time.monotonic() + 60
        while not Path(LOG + ".release").exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        assistant([{"type": "text", "text": "Main answer"}], api=request(23, 7))
        result(text="Main answer")
        return
    if mode == "reported_model":
        result(model_usage={"claude-sonnet-5-5": {"outputTokens": 5}})
        return
    if mode == "parallel_tools":
        for request_id, rpc_id in [("first", 41), ("second", 42)]:
            waiting[request_id] = [threading.Event(), None]
            send({"type": "control_request", "request_id": request_id, "request": {
                "subtype": "mcp_message", "server_name": "kernel", "message": {
                    "jsonrpc": "2.0", "id": rpc_id, "method": "tools/call", "params": {
                        "name": "run_code", "arguments": {"code": "print(1)"},
                    },
                },
            }})
        assistant([{"type": "text", "text": "Waiting"}])
        for request_id in ("first", "second"):
            if not waiting[request_id][0].wait(10):
                raise SystemExit(f"no answer to {request_id}")
            response = waiting.pop(request_id)[1]["response"]["mcp_response"]
            log({request_id: response["result"]["isError"]})
        result()
        return
    if web:
        api = {**request(0, 0), "model": "claude-sonnet-5"}
        assistant([{"type": "tool_use", "name": "WebSearch", "id": "web-1",
                    "input": {"query": prompt}}], api=api)
        send({"type": "user", "parent_tool_use_id": None, "session_id": SESSION,
              "message": {"role": "user", "content": [
                  {"type": "tool_result", "tool_use_id": "web-1", "content": "A public result."}]}})
        hits = [{"title": "Claude result", "url": "https://example.test/claude", "snippet": "A result"}]
        text = json.dumps(hits)
        assistant([{"type": "text", "text": text}], api={**request(0, 0), "model": "claude-sonnet-5"})
        result(text=text)
        return
    if mode == "plan_questions":
        tools = mcp({"jsonrpc": "2.0", "id": 31, "method": "tools/list"})["response"]["mcp_response"]["result"]["tools"]
        log({"plan_tools": tools, "plan_prompt": prompt})
        questions = [{"question": "Which checks?", "header": "Checks", "multiSelect": True,
                      "options": [{"label": label, "description": label, "preview": "Preview"}
                                  for label in ("Unit", "Integration", "Other")]}]
        reply = ask({"subtype": "can_use_tool", "tool_name": "AskUserQuestion",
                     "tool_use_id": "tu-question", "input": {"questions": questions}})
        log({"question_answer": reply})
        if "Before presenting the plan, use AskUserQuestion" in prompt:
            api = {**request(0, 0), "model": "claude-fake"}

            def event(e):
                send({"type": "stream_event", "event": e, "parent_tool_use_id": None,
                      "session_id": SESSION, "uuid": str(uuid.uuid4())})

            event({"type": "message_start", "message": {**api, "role": "assistant", "content": []}})
            block = {"type": "tool_use", "name": "mcp__kernel__propose_plan", "id": "tu-plan", "input": {}}
            event({"type": "content_block_start", "index": 0, "content_block": block})
            chunks = (' { "pla', 'n" : ', '"# Plan \\', r'"Claude\"\nDecision: \uD83', r'D\uDE', '97" }')
            for chunk in chunks:
                event({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "input_json_delta", "partial_json": chunk}})
            content = json.loads("".join(chunks))
            event({"type": "content_block_stop", "index": 0})
            assistant([{**block, "input": content}], api=api)
            event({"type": "message_stop"})
            reply = mcp({"jsonrpc": "2.0", "id": 32, "method": "tools/call", "params": {
                "name": "propose_plan", "arguments": content}})
            log({"plan_answer": reply})
        else:
            reply = mcp({"jsonrpc": "2.0", "id": 33, "method": "tools/call", "params": {
                "name": "propose_plan", "arguments": {"plan": "An invalid-time proposal."}}})
            log({"plan_refusal": reply})
        result()
        return
    global cut_done, stall_done, reasoning_cut_done
    if mode == "reasoning_cut_always" or (not reasoning_cut_done and mode in (
            "reasoning_cut_once", "reasoning_cut_with_marker", "reasoning_retry_tool", "reasoning_stream_usage")):
        reasoning_cut_done = True
        reasoning_cut({**request(0, 0), "model": "claude-opus-5-5", "usage": {"input_tokens": 5, "output_tokens": 1}},
                      reasoning=REASONING if mode == "reasoning_cut_with_marker" else "",
                      assistant_output=3 if mode == "reasoning_stream_usage" else 128000)
        return  # Claude Code's own retry, from scratch: it hangs until interrupted
    if mode in ("reasoning_resumable", "reasoning_resumable_limit"):
        cuts = ("delta",)
        if mode == "reasoning_resumable_limit" and not reasoning_cut_done:
            cuts = ("event", "delta", "event", "delta")
        reasoning_cut_done = True
        for resumable in cuts:
            reasoning_cut({**request(0, 0), "model": "claude-opus-5-5"}, resumable=resumable)
        if mode == "reasoning_resumable_limit":
            return  # Orcharness must interrupt after the third cut it leaves to Claude Code.
    if reasoning_cut_done and os.environ.get("FAKE_CUT_FOLLOWUP") == "text":
        assistant([{"type": "text", "text": "Answer after the output limit."}],
                  api=request(0, 500) if mode == "reasoning_resumable" else None,
                  resumed=mode == "reasoning_resumable")
        result()
        return
    if mode in ("stall_once", "ping_once", "stall_success", "stall_auth", "stall_503") and not stall_done:
        stall_done = True
        log({"stalled_at": time.monotonic()})
        if mode == "ping_once":
            log({"pings_started_at": time.monotonic()})
            while not interrupted.wait(0.04):
                send({"type": "stream_event", "event": {"type": "ping"},
                      "parent_tool_use_id": None, "session_id": SESSION, "uuid": str(uuid.uuid4())})
        return  # the request hangs: only an interrupt ends the turn
    if mode == "api_retry":
        # As Claude Code's own retries of an overloaded API: system frames, no model output.
        until, attempt = time.monotonic() + float(os.environ.get("FAKE_FOR", "2.5")), 0
        while time.monotonic() < until and not interrupted.is_set():
            attempt += 1
            send({"type": "system", "subtype": "api_retry", "attempt": attempt, "max_retries": 10,
                  "retry_delay_ms": 300, "error_status": 529, "error": "overloaded",
                  "session_id": SESSION, "uuid": str(uuid.uuid4())})
            time.sleep(0.3)
        log({"retries_ended_at": time.monotonic()})
    if mode == "ping_once":
        assistant([{"type": "text", "text": "Answer after the pings."}])
        result()
        return
    if mode == "tools":
        calls = int(os.environ.get("FAKE_CALLS", "1"))
        for n in range(1, calls + 1):
            tool_id = f"tu-{requests[0] + 1}-{n}"
            code = {"code": os.environ.get("FAKE_CODE", f"print('call {n}')")}
            assistant([{"type": "tool_use", "id": tool_id, "name": "mcp__kernel__run_code", "input": code}],
                      api=request(0, 0))
            answer = mcp({"jsonrpc": "2.0", "id": 100 + n, "method": "tools/call", "params": {
                "name": "run_code", "arguments": code, "_meta": {"claudecode/toolUseId": tool_id}}})
            log({"tool_answers": [block.get("text") for block in answer["response"]["mcp_response"]["result"]["content"]]})
        assistant([{"type": "text", "text": f"{calls} calls made."}], api=request(0, 0))
        result()
        return
    cuts_file = LOG + ".cuts"
    cuts_made = int(open(cuts_file).read()) if os.path.exists(cuts_file) else 0
    if mode == "cut_tool" and cuts_made < int(os.environ.get("FAKE_CUTS", "1")):
        with open(cuts_file, "w") as f:
            f.write(str(cuts_made + 1))
        api = {**request(0, 0), "model": "claude-opus-5-5"}

        def event(e):
            send({"type": "stream_event", "event": e, "parent_tool_use_id": None, "session_id": SESSION,
                  "uuid": str(uuid.uuid4())})

        event({"type": "message_start", "message": {**api, "role": "assistant", "content": []}})
        event({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "tu-cut", "name": "mcp__kernel__run_code", "input": {}}})
        event({"type": "content_block_delta", "index": 0, "delta": {
            "type": "input_json_delta", "partial_json": "{\"code\": \"open('big.txt', 'w').write('"}})
        event({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}, "usage": {"output_tokens": 128000}})
        event({"type": "message_stop"})
        text = ("API Error: Claude's response exceeded the 128000 output token maximum. To configure this "
                "behavior, set the CLAUDE_CODE_MAX_OUTPUT_TOKENS environment variable.")
        assistant([{"type": "text", "text": text}], error="unknown")
        result(is_error=True, text=text)
        return
    if mode == "cut_always" or (mode == "cut_once" and not cut_done):
        cut_done = True
        text = ("API Error: Claude's response exceeded the 128000 output token maximum. To configure this "
                "behavior, set the CLAUDE_CODE_MAX_OUTPUT_TOKENS environment variable.")
        assistant([{"type": "text", "text": text}], error="unknown")
        result(is_error=True, text=text)
        return
    if mode == "refusal":
        text = "API Error: Opus 5.5's safeguards flagged this session (https://www.anthropic.com/legal/aup)."
        assistant([{"type": "text", "text": text}], error="unknown")
        result(is_error=True, text=text)
        return
    if mode == "refusal_fallback":
        send({"type": "system", "subtype": "model_refusal_fallback", "original_model": "claude-opus-5-5",
              "fallback_model": "claude-opus-5", "api_refusal_category": "bio", "api_refusal_explanation": None,
              "scope": "session", "session_id": SESSION, "uuid": "u-fallback"})
    if mode == "compaction":
        # Frames as the Agent SDK types them (`SDKStatusMessage`, `SDKCompactBoundaryMessage`).
        send({"type": "system", "subtype": "status", "status": "compacting", "permissionMode": permission_mode,
              "session_id": SESSION, "uuid": str(uuid.uuid4())})
        send({"type": "system", "subtype": "compact_boundary", "session_id": SESSION, "uuid": str(uuid.uuid4()),
              "compact_metadata": {"trigger": "auto", "pre_tokens": 181000, "post_tokens": 42000,
                                   "duration_ms": 9100}})
        send({"type": "system", "subtype": "status", "status": None, "compact_result": "success",
              "permissionMode": permission_mode, "session_id": SESSION, "uuid": str(uuid.uuid4())})
        send({"type": "system", "subtype": "status", "status": None, "compact_result": "failed",
              "compact_error": "Conversation too long to summarize", "permissionMode": permission_mode,
              "session_id": SESSION, "uuid": str(uuid.uuid4())})
    if mode == "hang":
        return
    if mode == "other_session":
        until = time.monotonic() + float(os.environ.get("FAKE_FOR", "2.5"))
        while time.monotonic() < until and not interrupted.is_set():
            send({"type": "stream_event", "parent_tool_use_id": None, "session_id": "S2",
                  "uuid": str(uuid.uuid4()), "event": {"type": "content_block_delta", "index": 0,
                                                     "delta": {"type": "text_delta", "text": "other"}}})
            time.sleep(0.1)
        return
    if mode in ("stream", "stream_then_silent", "noise"):
        # A finite time of its own, whatever the client does.
        until = time.monotonic() + float(os.environ.get("FAKE_FOR", "2.5"))

        def frame(event, parent=None):
            if interrupted.is_set():
                raise Interrupted
            send({"type": "stream_event", "event": event, "parent_tool_use_id": parent,
                  "session_id": SESSION, "uuid": str(uuid.uuid4())})

        if mode == "noise":
            while time.monotonic() < until:
                frame({"type": "ping"})
                send({"type": "keep_alive"})
                send({"type": "system", "subtype": "status", "status": None, "session_id": SESSION,
                      "uuid": str(uuid.uuid4())})
                frame({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "text_delta", "text": "sub-agent"}}, parent="tu-sub")
                frame({"type": "content_block_stop", "index": 0})
                frame({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": ""}})
                time.sleep(0.05)
            log({"noise_ended_at": time.monotonic()})
            return
        api = {**request(0, 0), "model": "claude-fake"}
        frame({"type": "message_start", "message": {**api, "role": "assistant", "content": []}})
        frame({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})
        while time.monotonic() < until:
            frame({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "."}})
            time.sleep(0.1)
        log({"activity_ended_at": time.monotonic()})
        if mode == "stream_then_silent":
            return
        frame({"type": "content_block_stop", "index": 0})
        frame({"type": "message_stop"})
        assistant([{"type": "text", "text": "Answer after a long stream."}], api=api)
        result()
        return
    if mode == "reasoning_cut_late":
        until = time.monotonic() + float(os.environ.get("FAKE_FOR", "1"))
        api = {**request(0, 0), "model": "claude-opus-5-5"}

        def event(e):
            if interrupted.is_set():
                raise Interrupted
            send({"type": "stream_event", "event": e, "parent_tool_use_id": None, "session_id": SESSION,
                  "uuid": str(uuid.uuid4())})

        event({"type": "message_start", "message": {**api, "role": "assistant", "content": []}})
        event({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}})
        while time.monotonic() < until:
            event({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "."}})
            time.sleep(0.1)
        event({"type": "content_block_stop", "index": 0})
        event({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}, "usage": {"output_tokens": 128000}})
        event({"type": "message_stop"})
        log({"cut_at": time.monotonic()})
        return  # Claude Code's own retry: it hangs until interrupted
    if mode in ("started_hang", "late_start_hang"):
        if mode == "late_start_hang":
            time.sleep(1.5)
        assistant([{"type": "text", "text": "Je commence."}], api=request(0, 0))
        return
    if mode == "crash":
        sys.stderr.write("fatal: out of memory, token sk-ant-api03-abcdefghijklmnopqrstuvwxyz\n")
        sys.stderr.flush()
        os._exit(3)
    if mode == "exit":
        sys.stdout.flush()
        os._exit(0)
    if mode == "text":
        assistant([{"type": "text", "text": "Hello."}])
        result()
        return
    if mode == "auth":
        assistant([{"type": "text", "text": "Not logged in · Please run /login"}], error="authentication_failed")
        result(is_error=True, text="Not logged in · Please run /login")
        return
    if mode == "auto_classifier" and "Replace the function" in prompt:
        assert permission_mode == "auto"
        denials = []
        for tool_id in ["tu-denied-advisory", "tu-denied-result"]:
            name = "mcp__kernel__run_code"
            code = {"code": "raise AssertionError('PRIVATE_CELL_LITERAL')"}
            reason = ("Auto mode blocked this action: [Destructive or Unwanted Actions] "
                      "sk-ant-api03-abcdefghijklmnopqrstuvwxyz")
            assistant([{"type": "tool_use", "id": tool_id, "name": name, "input": code}])
            if tool_id == "tu-denied-advisory":
                for _ in range(2):
                    send({"type": "system", "subtype": "permission_denied", "tool_use_id": tool_id,
                          "tool_name": name, "decision_reason_type": "classifier", "message": reason,
                          "session_id": SESSION, "uuid": str(uuid.uuid4())})
            send({"type": "user", "parent_tool_use_id": None, "session_id": SESSION,
                  "message": {"role": "user", "content": [
                      {"type": "tool_result", "tool_use_id": tool_id, "is_error": True,
                       "content": reason}]}})
            denials.append({"tool_name": name, "tool_use_id": tool_id, "tool_input": code})
        assistant([{"type": "text", "text": "The classifier refused the edits."}])
        result(denials=denials)
        return
    if mode == "auto_classifier":
        assert permission_mode == "auto"
        if not all(prompt.count(f"({tool_id})") == 1
                   for tool_id in ["tu-denied-advisory", "tu-denied-result"]):
            result(is_error=True, text="Missing or repeated recovery guidance.")
            return
        log({"classifier_guidance": prompt})
        assistant([{"type": "text", "text": "I received the guidance."}])
        result()
        return
    if mode == "sdk_auto_prompt" and "Explore" in prompt:
        assistant([{"type": "text", "text": "Plan ready."}])
        result()
        return
    if mode == "native":
        send({"type": "system", "subtype": "model_refusal_no_fallback", "original_model": "claude-fake",
              "api_refusal_category": "cyber", "api_refusal_explanation": None, "session_id": SESSION,
              "content": "refused", "uuid": "u1"})
        assistant([{"type": "tool_use", "id": "tu1", "name": "Bash", "input": {"command": "ls"}}])
        send({"type": "user", "parent_tool_use_id": None, "session_id": SESSION, "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "tu1", "is_error": False, "content": "a.txt"}]}})
        assistant([{"type": "text", "text": f"Instruction \"{prompt}\": a.txt"}])
        result()
        return
    permission = ask({"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "rm -rf /"},
                      "tool_use_id": "tu0"})
    log({"permission_answer": permission})
    code = {"code": os.environ.get("FAKE_CODE", "total = 3 + 5\nprint('total', total)\ntotal")}
    call = {"type": "tool_use", "id": "tu1", "name": "mcp__kernel__run_code", "input": code}
    if os.environ.get("FAKE_STREAMED") == "1":
        streamed(request(0, 500), [{"type": "thinking", "thinking": "a long cell"}, call], 24464)
    else:
        assistant([call], api=request(0, 500), resumed=mode == "reasoning_resumable")
    if mode in ("auto_prompt", "sdk_auto_prompt"):
        approval = ask({"subtype": "can_use_tool", "tool_name": "mcp__kernel__run_code",
                        "input": code, "tool_use_id": "tu1"})
        log({"kernel_permission_answer": approval})
        if approval["response"]["behavior"] != "allow":
            assistant([{"type": "text", "text": "Permission denied."}])
            result()
            return
    tool = mcp({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
        "name": "run_code", "arguments": code,
        "_meta": {"claudecode/toolUseId": "tu1"}}})
    log({"tool_answer": tool})
    read_steered("tu1")
    text = tool["response"]["mcp_response"]["result"]["content"][0]["text"]
    answer = request(500, 40)
    blocks = [{"type": "thinking", "thinking": "the kernel answered"},
              {"type": "text", "text": f"Instruction \"{prompt}\". I got:\n{text}"}]
    if os.environ.get("FAKE_STREAMED") == "1":
        streamed(answer, blocks, 7)
    else:
        for block in blocks:
            assistant([block], api=answer)
    result()


def stream():
    global queued_once, queued_prompt
    for line in sys.stdin:
        message = json.loads(line)
        log({"received": message})
        kind = message.get("type")
        if kind == "control_response":
            slot = waiting.get(message["response"]["request_id"])
            if slot:
                slot[1] = message["response"]
                slot[0].set()
        elif kind == "control_request":
            request = message["request"]

            def answer(request_id=message["request_id"], request=request):
                global permission_mode, queued_prompt
                if request["subtype"] == "initialize" and os.environ.get("FAKE_KILL_PID"):
                    keep({"prompt": "(written before the host died)"})
                    log({"killed_host": os.environ["FAKE_KILL_PID"]})
                    os.kill(int(os.environ["FAKE_KILL_PID"]), 9)
                    return
                if request["subtype"] == "initialize" and request.get("sdkMcpServers"):
                    log({"mcp_initialize": mcp_initialize()})
                if request["subtype"] == "initialize" and os.environ.get("FAKE_INIT_DELAY"):
                    time.sleep(float(os.environ["FAKE_INIT_DELAY"]))
                reply, stopped = {}, False
                if request["subtype"] == "initialize" and os.environ.get("FAKE_SDK_VERSION"):
                    if os.environ.get("FAKE_REFUSE_COLD_EFFORT") == "1" and "--effort" in sys.argv:
                        send({"type": "control_response", "response": {
                            "subtype": "error", "request_id": request_id,
                            "errorKind": "model_selection", "error": "effort not available"}})
                        return
                    reply.update({"sdkVersion": os.environ["FAKE_SDK_VERSION"],
                                  "bridgeVersion": int(os.environ["FAKE_SDK_PROTOCOL"])})
                if request["subtype"] == "interrupt" and os.environ.get("FAKE_INTERRUPT_IGNORE") == "1":
                    log({"interrupt": "ignored", "interrupt_at": time.monotonic()})
                    return
                if request["subtype"] == "interrupt" and os.environ.get("FAKE_INTERRUPT_ERROR") \
                        and running.is_set():
                    # As the bridge when `session.interrupt()` throws: an error, and the turn
                    # still ends on its own a little later.
                    send({"type": "control_response", "response": {
                        "subtype": "error", "request_id": request_id, "error": "interrupt failed"}})
                    log({"interrupt": "error"})
                    time.sleep(float(os.environ["FAKE_INTERRUPT_ERROR"]))
                    assistant([{"type": "text", "text": "Natural answer after a failed interrupt."}])
                    result()
                    return
                if (os.environ.get("FAKE_REFUSE_EFFORT") == "1" and request["subtype"] == "apply_flag_settings"
                        and request["settings"].get("effortLevel") is not None):
                    send({"type": "control_response", "response": {"subtype": "error", "request_id": request_id,
                                                                   "error": "effort not available"}})
                    return
                if request["subtype"] == "interrupt":
                    mode = os.environ.get("FAKE_TURN")
                    if running.is_set() and mode == "stall_success":
                        assistant([{"type": "text", "text": "Natural answer before the receipt."}])
                        result()
                    if running.is_set() and mode == "stall_auth":
                        assistant([{"type": "text", "text": "Please run /login"}], error="authentication_failed")
                        result(is_error=True, text="Please run /login")
                    if running.is_set() and mode == "stall_503":
                        text = "API Error: 503 Service Unavailable"
                        assistant([{"type": "text", "text": text}], error="server_error")
                        result(is_error=True, text=text)
                    if running.is_set() and mode == "reasoning_retry_tool":
                        send({"type": "result", "subtype": "success", "is_error": False,
                              "user_message_uuid": str(uuid.uuid4()), "session_id": SESSION})
                        log({"obsolete_mcp": mcp({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {
                            "name": "run_code", "arguments": {"code": "raise AssertionError('obsolete retry ran')"},
                            "_meta": {"claudecode/toolUseId": "obsolete"}}})})
                    reply, stopped = interrupt(request.get("cancel_queued", False))
                if request["subtype"] == "set_permission_mode":
                    if os.environ.get("FAKE_MODE_FAIL") == "1" and not mode_failed[0]:
                        mode_failed[0] = True
                        send({"type": "control_response", "response": {"subtype": "error",
                              "request_id": request_id, "error": "mode refused"}})
                        return
                    permission_mode = request["mode"]
                    if os.environ.get("FAKE_MODE_DELAY"):
                        time.sleep(float(os.environ["FAKE_MODE_DELAY"]))
                if request["subtype"] == "get_context_usage":
                    maximum = 200000 if os.environ.get("FAKE_TURN", "").startswith("reasoning_") else 100
                    reply = {"categories": [{"id": "messages", "name": "Messages", "tokens": 5, "kind": "used"}],
                             "gridRows": [[{}]], "totalTokens": 5, "maxTokens": maximum}
                if request["subtype"] == "initialize" and os.environ.get("FAKE_TURN") == "reported_model":
                    reply["models"] = [{"value": "default", "displayName": "Default (recommended)",
                                        "resolvedModel": "claude-opus-5-5", "description": "Opus 5.5",
                                        "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]}]
                send({"type": "control_response", "response": {"subtype": "success", "request_id": request_id,
                                                               "response": reply}})
                if request["subtype"] == "interrupt" and reply.get("still_queued") and mode != "queue_survives":
                    pending, queued_prompt = queued_prompt, None
                    start_turn(pending["message"]["content"], pending["uuid"])
                if stopped:
                    if os.environ.get("FAKE_ABORT_DELAY"):
                        time.sleep(float(os.environ["FAKE_ABORT_DELAY"]))
                    if os.environ.get("FAKE_TURN") == "reasoning_retry_tool":
                        log({"obsolete_permission": ask({"subtype": "can_use_tool",
                             "tool_name": "mcp__kernel__run_code", "input": {}, "tool_use_id": "obsolete"},
                             observe_interrupt=False)})
                    if os.environ.get("FAKE_LATE"):
                        time.sleep(float(os.environ["FAKE_LATE"]))
                        send({"type": "assistant", "parent_tool_use_id": None, "session_id": SESSION,
                              "message": {"role": "assistant", "model": "claude-fake",
                                          "content": [{"type": "text", "text": "Late answer of the stopped turn."}]}})
                    log({"aborted_result_at": time.monotonic()})
                    interrupted_result()
                if request["subtype"] == "initialize" and request.get("sdkMcpServers"):
                    mcp({"jsonrpc": "2.0", "method": "notifications/initialized"})
                    log({"tools_list": mcp({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})})

            threading.Thread(target=answer, daemon=True).start()
        elif kind == "user":
            log({"prompt_at": time.monotonic()})
            mode = os.environ.get("FAKE_TURN", "tool")
            if mode in ("queue_prompt", "queue_survives") and not queued_once:
                queued_once = True
                queued_prompt = message
                log({"queued_prompt": message["uuid"]})
                continue
            if mode == "queue_survives" and queued_prompt is not None:
                # Reusing this process releases the surviving prompt before the next one.
                pending, queued_prompt = queued_prompt, None
                log({"released_queue": pending["uuid"]})
                start_turn(pending["message"]["content"], pending["uuid"])
            if message.get("priority") == "next" and running.is_set():
                with turn_lock:
                    steered.append(message)
                continue
            if mode in ("steer_queued", "steer_overloaded", "steer_two", "steer_unnamed"):
                scripted_steering(message, mode)
                continue
            threading.Thread(target=start_turn, args=(message["message"]["content"], message.get("uuid")),
                             daemon=True).start()


def main():
    args = sys.argv[1:]
    log({"argv": args, "config_dir": os.environ.get("CLAUDE_CONFIG_DIR"), "cwd": os.getcwd(),
         "inherited": sorted(k for k in os.environ if k.startswith(("CLAUDE", "ANTHROPIC", "CMUX"))),
         "refusal_fallback_disabled": os.environ.get("CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK"),
         "refusal_catch_all": os.environ.get("CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL")})
    if args[:2] == ["auth", "status"]:
        signed_in = os.environ.get("FAKE_SIGNED_IN") == "1"
        print(json.dumps({"loggedIn": signed_in, "authMethod": "claude.ai" if signed_in else "none",
                          "email": "kevin@example.test" if signed_in else None,
                          "subscriptionType": "max" if signed_in else None,
                          **({"orgId": os.environ["FAKE_ORG"]} if signed_in and os.environ.get("FAKE_ORG") else {}),
                          "configDirectory": os.environ.get("CLAUDE_CONFIG_DIR")}))
        return
    if "--output-format" in args and args[args.index("--output-format") + 1] == "json":
        mode = Path(LOG + ".title").read_text()
        log({"title_prompt": sys.stdin.read(), "empty_cwd": not os.listdir(), "title_mode": mode})
        if mode == "hang":
            threading.Event().wait()
        if mode == "manual":
            deadline = time.monotonic() + 60
            while not Path(LOG + ".title_release").exists() and time.monotonic() < deadline:
                time.sleep(0.02)
        print(json.dumps({"type": "result", "subtype": "success",
                          "is_error": mode == "fail", "result": '“Réparer les titres.”',
                          "stop_reason": "end_turn", "total_cost_usd": 0.001,
                          "usage": {"input_tokens": 20, "output_tokens": 5}}))
        return
    # `-p` from orcharness; the Agent SDK (bridge) starts the CLI in stream-json without it.
    if "-p" in args or "--input-format" in args:
        open_session(args)
        if os.environ.get("FAKE_LIFETIME"):
            threading.Timer(float(os.environ["FAKE_LIFETIME"]), lambda: os._exit(7)).start()
        stream()


if __name__ == "__main__":
    main()
