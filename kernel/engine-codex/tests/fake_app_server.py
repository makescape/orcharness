"""Fake `codex app-server` for tests: same JSONL framing and methods as the
0.164.0 protocol, scripted turns. Every client message is logged to FAKE_LOG.

FAKE_SIGNED_IN=1   account/read answers with a ChatGPT account
FAKE_SIGNED_IN=apikey  account/read answers with an API key login
                   (`account/login/start` with `chatgptDeviceCode` answers a verification URL and a code)
A sign-in is kept where `cli_auth_credentials_store` says, as Codex keeps it: `file` writes
`$CODEX_HOME/auth.json` (fake tokens), which account/read of a later start reads back;
`keyring` on Linux first reaches the session bus (`/run/user/<uid>/bus`), which the engine
profile refuses, and the sign-in then fails; elsewhere it stays in memory.
FAKE_TURN=tool     turn: Codex approval request, one run_code call, a reply
FAKE_TURN=hang     turn never completes (timeout test)
FAKE_TURN=crash    the process dies during the turn (code 3, a secret on stderr)
FAKE_TURN=usage-limit  the weekly window is used up: a rate-limit update, then the turn fails
FAKE_TURN=quota-warning  the weekly window reaches 85 % early in its week (twice the same update,
                   the five-hour one at 40 %), then a reply
FAKE_TURN=compaction  Codex compacts the thread (item and deprecated notification), then as `tool`
FAKE_TURN=tools    takes `turn/steer` at any time: its model reads the text with its next request (`steer_read`)
FAKE_TURN=tools    FAKE_CALLS run_code calls in a row (code FAKE_CODE, else a print), then a reply; FAKE_CALLS=7,2 makes 7 in the
                   first turn and 2 in the next ones (default 1). Each turn has its own id (`U<n>`)
                   and interruption. `turn/interrupt` stops the turn's worker, which records the
                   call still waiting (`pending_at_interrupt`) and leaves it pending; only then is
                   `turn/completed` (interrupted) sent. The engine's answer that comes for it
                   later ("Operation aborted") is logged as `late_answer`. That a real
                   app-server accepts such an answer is an assumption: its schema (0.172.0)
                   only has a `serverRequest/resolved` notification, never observed on an
                   interrupt here.
FAKE_TURN=fail_once the first turn fails (`turn/completed` with `status: failed`), later ones as `tool`
FAKE_TURN=hang_once the first turn never completes until interrupted, later ones as `tool`
FAKE_TURN=stream   the model writes a text delta every 0.1 s for FAKE_FOR seconds (default 2.5),
                   then its message and `turn/completed`
FAKE_TURN=stream_then_silent  as stream, then nothing more (until interrupted)
FAKE_TURN=noise    for FAKE_FOR seconds, every 0.05 s, notifications that are not this turn's
                   model producing (another turn's and another thread's deltas, rate limits, a
                   retry announced, a command's output, a native command's item started and
                   completed, an empty delta of this turn, an unknown method), then nothing more
FAKE_CALL_AT_INTERRUPT=1  with `tools`: a new `run_code` call (`late-call`) reaches the client
                   between its `turn/interrupt` and the interrupted `turn/completed`
FAKE_LIFETIME=s    the fake exits by itself after s seconds, whatever the client waits for
FAKE_STRICT=1      every turn has its own id (`U<n>`) and request ids (`s-1-U<n>`, `s-2-U<n>`);
                   `turn/interrupt` drops the turn's pending request (`pending_at_interrupt`)
                   before `turn/completed`, and `turn/start` is refused while a request of an
                   earlier turn is neither answered nor dropped (`turn_refused_pending`)
FAKE_TOOLS=ok      tool list (raw `additional_tools` item) reaching run_code only (default)
FAKE_TOOLS=collab  same list plus the `collaboration` sub-agent namespace
FAKE_TOOLS=none    no tool list before the tool call
FAKE_TURN=refresh  Codex asks the client for a new ChatGPT token (`account/chatgptAuthTokens/refresh`),
                   logs the answer (`refresh_answer`), then the turn fails as unauthorized
FAKE_ECHO_LOGIN=1  a borrowed login (`chatgptAuthTokens`) is refused with its token in the error,
                   and the token is written on stderr as a diagnostic
FAKE_VERSION=x     version announced in `initialize` (default 0.164.0)
FAKE_OWNER=w/u     account/read names the workspace and its user, as Codex does from a version later
                   than 0.164.0; FAKE_OWNER=w, the workspace alone, as 0.164.0
FAKE_INJECT_FAIL=1 `thread/inject_items` is refused
FAKE_MODELS=fail   `debug models` fails
FAKE_CONFIGURED_MODEL, FAKE_CONFIGURED_EFFORT synthetic effective settings returned by `thread/read`
FAKE_CODE=...      code of the run_code call (default: an addition)
FAKE_WEB_BAD=1    search returns malformed output
FAKE_WEB_MCP_KEEP=...  named search server ignores the CLI disable override
FAKE_WEB_TOOL=x   extra tool advertised by the search thread
FAKE_WEB_INPUT=x  request user input via RPC (sync) or a raw tool call (async)

`fake_app_server.py debug models` prints a model catalog, like `codex debug models`.
"""
import json
import os
import socket
import sys
import threading
import time
from pathlib import Path

LOG = os.environ["FAKE_LOG"]
signed_in = os.environ.get("FAKE_SIGNED_IN") == "1"
api_key = os.environ.get("FAKE_SIGNED_IN") == "apikey"
lock = threading.Lock()
steer_lock = threading.Lock()
waiting = {}
raw_events = False
tools_sent = False
turns_started = 0
# Each `thread/start` gets its own id (`T<n>`); turns run in the last one started.
threads_started = 0
current_thread = "T1"
# Per turn of `tools`: its interruption, and the worker's word that it saw it.
interrupts = {}
stopped_workers = {}
# Messages of `turn/steer` that the model of a `tools` turn did not read yet, and that turn
# while it runs: they go with its next request, and a turn that has some left goes on.
steered = []
steerable = None
abandoned = set()
web_search = 'web_search="live"' in sys.argv
side_question = not web_search and 'sandbox_mode="read-only"' in sys.argv


def log(entry):
    with open(LOG, "a") as f:
        f.write(json.dumps(entry) + "\n")


def send(message):
    with lock:
        sys.stdout.write(json.dumps(message) + "\n")
        sys.stdout.flush()


def ask(request_id, method, params, interrupt=None):
    """Server → client request; blocks until the client answers. With `interrupt` (an
    event of the turn): `None` once it is set, the request left pending."""
    event = threading.Event()
    waiting[request_id] = [event, None]
    send({"id": request_id, "method": method, "params": params})
    for _ in range(600):
        if event.wait(0.05):
            return waiting.pop(request_id)[1]
        if interrupt is not None and interrupt.is_set():
            # Logged before the request counts as dropped: the turn's completion, which
            # waits for that, can then never be published ahead of this line.
            log({"pending_at_interrupt": request_id})
            abandoned.add(request_id)
            return None
    raise SystemExit(f"no answer to {method}")


def pending_requests():
    """Requests sent to the client, neither answered nor dropped at an interrupt."""
    return [rid for rid, slot in list(waiting.items()) if slot[1] is None and rid not in abandoned]


STORE = next((arg.split("=", 1)[1].strip('"') for arg in sys.argv
              if arg.startswith("cli_auth_credentials_store=")), None)


def stored_login():
    if STORE != "file":
        return False
    try:
        return json.loads(Path(os.environ["CODEX_HOME"], "auth.json").read_text()).get("auth_mode") == "chatgpt"
    except (KeyError, OSError, ValueError):
        return False


def keep_login():
    """Keeps a sign-in where Codex would; the reason it could not, else None."""
    if STORE == "file":
        Path(os.environ["CODEX_HOME"], "auth.json").write_text(json.dumps({
            "auth_mode": "chatgpt",
            "tokens": {"access_token": "fake-own-access", "refresh_token": "fake-own-refresh", "account_id": "acct-own"},
        }))
    elif STORE == "keyring" and sys.platform.startswith("linux"):
        try:
            with socket.socket(socket.AF_UNIX) as bus:
                bus.connect(f"/run/user/{os.getuid()}/bus")
        except OSError as error:
            return f"failed to save CLI auth to keyring: {error}"
    return None


def account():
    if signed_in or stored_login():
        answer = {"account": {"type": "chatgpt", "email": "kevin@example.test", "planType": "pro"}, "requiresOpenaiAuth": True}
        workspace, _, user = os.environ.get("FAKE_OWNER", "").partition("/")
        if workspace:
            answer["workspaceRouting"] = {"chatgptAccountId": workspace}
        if user:
            answer["userId"] = user
        return answer
    if api_key:
        return {"account": {"type": "apiKey"}, "requiresOpenaiAuth": True}
    return {"account": None, "requiresOpenaiAuth": True}


def tool_list():
    if side_question:
        tools = [] if not os.environ.get("FAKE_WEB_TOOL") else [{"type": "function", "name": os.environ["FAKE_WEB_TOOL"]}]
        return {"type": "additional_tools", "id": "at_1", "role": "developer", "tools": tools}
    if web_search:
        functions = [
            {"type": "function", "name": name}
            for name in ("request_user_input", "request_user_input_async",
                         "list_mcp_resources", "list_mcp_resource_templates", "read_mcp_resource")
        ]
        if extra := os.environ.get("FAKE_WEB_TOOL"):
            functions.append({"type": "function", "name": extra})
        return {"type": "additional_tools", "id": "at_1", "role": "developer", "tools": [
            {"type": "web_search"},
            {"type": "namespace", "name": "functions", "tools": functions},
            {"type": "namespace", "name": "clock",
             "tools": [{"type": "function", "name": "curr_time"}]},
        ]}
    sections = "".join(f"\n### `{name}`\nA tool.\n" for name in ("apply_patch", "run_code"))
    namespaces = [{"type": "namespace", "name": "functions", "description": "", "tools": [
        {"type": "custom", "name": "exec", "description": "Run JavaScript code." + sections},
        {"type": "function", "name": "wait"},
    ]}]
    if os.environ.get("FAKE_TOOLS") == "collab":
        namespaces.append({"type": "namespace", "name": "collaboration", "description": "", "tools": [
            {"type": "function", "name": "spawn_agent"}]})
    return {"type": "additional_tools", "id": "at_1", "role": "developer", "tools": namespaces}


def read_steered(request):
    """The model of a `tools` turn starts a request: it reads what waited."""
    with steer_lock:
        read, steered[:] = list(steered), []
    if read:
        log({"steer_read": read, "with": request})
    return read


def run_turn(thread_id, turn_id, prompt):
    global tools_sent, steerable
    # Like Codex: once per thread, before the model runs, only with raw events.
    if raw_events and not tools_sent and os.environ.get("FAKE_TOOLS", "ok") != "none":
        tools_sent = True
        send({"method": "rawResponseItem/completed", "params": {"threadId": thread_id, "turnId": turn_id, "item": tool_list()}})
    if side_question:
        send({"method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id,
              "item": {"type": "agentMessage", "id": "m1", "text": "Side answer fixture"}}})
        send({"method": "turn/completed", "params": {"threadId": thread_id,
              "turn": {"id": turn_id, "status": "completed", "items": []}}})
        return
    if web_search:
        if os.environ.get("FAKE_WEB_TOOL"):
            return
        if os.environ.get("FAKE_WEB_INPUT") == "sync":
            answer = ask("web-input", "item/tool/requestUserInput", {
                "threadId": thread_id, "turnId": turn_id, "questions": []})
            log({"web_input_answer": answer})
            return
        if os.environ.get("FAKE_WEB_INPUT") == "async":
            send({"method": "rawResponseItem/completed", "params": {
                "threadId": thread_id, "turnId": turn_id,
                "item": {"type": "function_call", "namespace": "functions",
                         "name": "request_user_input_async", "arguments": "{}"}}})
            return
        items = [
            {"type": "webSearch", "id": "ws1", "query": prompt},
            {"type": "agentMessage", "id": "m1",
             "text": json.dumps({"results": [{"title": "Codex result", "url": "https://example.test/codex", "snippet": "A result"}]})
             if os.environ.get("FAKE_WEB_BAD") != "1" else "search results:"},
        ]
        for item in items:
            send({"method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "item": item}})
        send_usage(thread_id, turn_id, 12, 3, 12, 3)
        send({"method": "turn/completed", "params": {"threadId": thread_id,
              "turn": {"id": turn_id, "status": "completed", "items": []}}})
        return
    mode = os.environ.get("FAKE_TURN", "tool")
    if mode == "checklist":
        for update in [
            {"threadId": thread_id, "turnId": "old-turn", "explanation": None,
             "plan": [{"step": "Stale", "status": "inProgress"}]},
            {"threadId": thread_id, "turnId": turn_id, "explanation": "Start",
             "plan": [{"step": "Read logs", "status": "pending"}, {"step": "Check retries", "status": "inProgress"}]},
            {"threadId": thread_id, "turnId": turn_id, "explanation": None,
             "plan": [{"step": "Read logs", "status": "completed"}, {"step": "Check retries", "status": "completed"}]},
        ]:
            send({"method": "turn/plan/updated", "params": update})
        send({"method": "turn/completed", "params": {"threadId": thread_id,
              "turn": {"id": turn_id, "status": "completed", "items": []}}})
        return
    if mode == "parallel_tools":
        context = {"threadId": thread_id, "turnId": turn_id}
        for call in ("first", "second"):
            waiting[call] = [threading.Event(), None]
            send({"id": call, "method": "item/tool/call", "params": {
                **context, "callId": call, "tool": "run_code", "arguments": {"code": "print(1)"}}})
        send({"method": "item/agentMessage/delta", "params": {**context, "delta": "Waiting"}})
        for call in ("first", "second"):
            if not waiting[call][0].wait(10):
                raise SystemExit(f"no answer to {call}")
            log({call: waiting.pop(call)[1]["result"]["success"]})
        send({"method": "turn/completed", "params": {"threadId": thread_id,
              "turn": {"id": turn_id, "status": "completed", "items": []}}})
        return
    if mode == "structured":
        context = {"threadId": thread_id, "turnId": turn_id}
        send({"method": "item/agentMessage/delta", "params": {
            **context, "itemId": "progress", "delta": "Progress only."}})
        send({"method": "item/completed", "params": {
            **context, "item": {"type": "agentMessage", "id": "progress",
                                "phase": "commentary", "text": "Progress only."}}})
        if "Missing structured response" in prompt:
            send({"method": "item/completed", "params": {
                **context, "item": {"type": "agentMessage", "id": "partial",
                                    "phase": "partial_answer",
                                    "text": '{"verdict":"pass","findings":[]}'}}})
        if "Missing structured response" not in prompt:
            if "Malformed structured response" in prompt:
                reply = '{"verdict":'
            elif "Mismatched structured response" in prompt:
                reply = '{"verdict":true,"findings":[]}'
            elif "Plain response" in prompt:
                reply = "Ordinary reply."
            else:
                reply = '{"verdict":"pass","findings":[]}'
            send({"method": "item/completed", "params": {
                **context, "item": {"type": "agentMessage", "id": "final",
                                    "phase": "final_answer", "text": reply}}})
        send({"method": "turn/completed", "params": {
            "threadId": thread_id, "turn": {"id": turn_id, "status": "completed", "items": []}}})
        return
    if mode == "plan":
        context = {"threadId": thread_id, "turnId": turn_id}
        options = [{"label": label, "description": label} for label in ("Fast", "Thorough", "Other")]
        question = {"id": "strategy", "header": "Strategy", "question": "Which strategy?", "options": options}
        secret = {"id": "hidden", "header": "Hidden", "question": "Secret text", "isSecret": True, "options": options}
        log({"secret_answer": ask(91, "item/tool/requestUserInput", {**context, "questions": [secret]})})
        log({"question_answer": ask("question-1", "item/tool/requestUserInput", {
            **context, "questions": [secret, question]})})
        send({"method": "item/plan/delta", "params": {**context, "itemId": "p1", "delta": "# Preview"}})
        send({"method": "item/completed", "params": {
            **context, "item": {"type": "plan", "id": "p1", "text": "# Final plan"}}})
        send({"method": "turn/completed", "params": {
            "threadId": thread_id, "turn": {"id": turn_id, "status": "completed", "items": []}}})
        return
    if mode == "settle-cumulative":
        send_usage(thread_id, turn_id, 12, 3, 12, 3)
        send_usage(thread_id, turn_id, 12, 3, 12, 3)
        return
    if mode in ("hang", "settle-completed", "settle-interrupted"):
        return
    if mode in ("stream", "stream_then_silent", "noise"):
        # A finite time of its own, whatever the client does.
        until = time.monotonic() + float(os.environ.get("FAKE_FOR", "2.5"))
        stopped = interrupts[turn_id]
        ours = {"threadId": thread_id, "turnId": turn_id}
        if mode == "noise":
            while time.monotonic() < until and not stopped.is_set():
                send({"method": "item/agentMessage/delta", "params": {
                    "threadId": thread_id, "turnId": "U0", "itemId": "old", "delta": "late"}})
                send({"method": "item/agentMessage/delta", "params": {
                    "threadId": "T2", "turnId": turn_id, "itemId": "other", "delta": "other thread"}})
                send({"method": "account/rateLimits/updated", "params": {"rateLimits": {
                    "limitId": "codex", "primary": {"usedPercent": 1}}}})
                send({"method": "error", "params": {**ours, "willRetry": True,
                      "error": {"message": "Reconnecting... 1/5", "codexErrorInfo": "other"}}})
                send({"method": "item/commandExecution/outputDelta", "params": {
                    **ours, "itemId": "cmd", "delta": "output"}})
                send({"method": "thread/status/changed", "params": {"threadId": thread_id}})
                command = {"type": "commandExecution", "id": "cmd", "command": "ls", "status": "completed"}
                send({"method": "item/started", "params": {**ours, "startedAtMs": 1, "item": command}})
                send({"method": "item/completed", "params": {**ours, "completedAtMs": 1, "item": command}})
                send({"method": "item/agentMessage/delta", "params": {**ours, "itemId": "m0", "delta": ""}})
                send({"method": "item/reasoning/summaryPartAdded", "params": {
                    **ours, "itemId": "r0", "summaryIndex": 0}})
                send({"method": "made/up", "params": ours})
                time.sleep(0.05)
            log({"noise_ended": True})
            return
        item = {"type": "agentMessage", "id": "m1", "text": ""}
        send({"method": "item/started", "params": {**ours, "startedAtMs": 1, "item": item}})
        while time.monotonic() < until and not stopped.is_set():
            send({"method": "item/agentMessage/delta", "params": {**ours, "itemId": "m1", "delta": "."}})
            time.sleep(0.1)
        log({"activity_ended": True})
        if mode == "stream_then_silent" or stopped.is_set():
            return
        send({"method": "item/completed", "params": {**ours, "completedAtMs": 1,
              "item": {"type": "agentMessage", "id": "m1", "text": "Answer after a long stream."}}})
        send({"method": "turn/completed", "params": {"threadId": thread_id,
              "turn": {"id": turn_id, "status": "completed", "items": []}}})
        return
    if mode == "hang_once" and turn_id == "U1":
        return
    if mode == "refresh":
        answer = ask("refresh-1", "account/chatgptAuthTokens/refresh", {"reason": "unauthorized"})
        log({"refresh_answer": answer})
        error = {"message": "unauthorized", "codexErrorInfo": "unauthorized"}
        send({"method": "error", "params": {"threadId": thread_id, "turnId": turn_id,
              "willRetry": False, "error": error}})
        send({"method": "turn/completed", "params": {"threadId": thread_id,
              "turn": {"id": turn_id, "status": "failed", "error": error, "items": []}}})
        return
    if mode == "usage-limit":
        send({"method": "account/rateLimits/updated", "params": {"rateLimits": {
            "limitId": "codex",
            "primary": {"usedPercent": 40, "windowDurationMins": 300, "resetsAt": 1800000000},
            "secondary": {"usedPercent": 100, "windowDurationMins": 10080, "resetsAt": 1800500000}}}})
        error = {"message": "You've hit your usage limit.", "codexErrorInfo": "usageLimitExceeded"}
        send({"method": "error", "params": {"threadId": thread_id, "turnId": turn_id,
              "willRetry": False, "error": error}})
        send({"method": "turn/completed", "params": {"threadId": thread_id,
              "turn": {"id": turn_id, "status": "failed", "error": error, "items": []}}})
        return
    if mode == "quota-warning":
        # A week that started a day ago: its first seventh.
        reset = int(time.time()) + 6 * 86400
        for _ in range(2):
            send({"method": "account/rateLimits/updated", "params": {"rateLimits": {
                "limitId": "codex",
                "primary": {"usedPercent": 40, "windowDurationMins": 300, "resetsAt": reset},
                "secondary": {"usedPercent": 85, "windowDurationMins": 10080, "resetsAt": reset}}}})
        send({"method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "completedAtMs": 1,
              "item": {"type": "agentMessage", "id": "m1", "text": "Fait."}}})
        send({"method": "turn/completed", "params": {"threadId": thread_id,
              "turn": {"id": turn_id, "status": "completed", "items": []}}})
        return
    if mode in ("fail_once", "timeout_once", "overflow_once") and turns_started == 1:
        error = {
            "fail_once": {"message": "stream ended before the response completed", "codexErrorInfo": "other"},
            "timeout_once": {"message": "request timed out"},
            "overflow_once": {"message": "context window full", "codexErrorInfo": "contextWindowExceeded"},
        }[mode]
        send({"method": "error", "params": {"threadId": thread_id, "turnId": turn_id,
              "willRetry": False, "error": error}})
        send({"method": "turn/completed", "params": {"threadId": thread_id,
              "turn": {"id": turn_id, "status": "failed", "error": error, "items": []}}})
        return
    if mode == "tools":
        counts = os.environ.get("FAKE_CALLS", "1").split(",")
        calls = int(counts[min(int(turn_id[1:]), len(counts)) - 1])
        for n in range(1, calls + 1):
            code = os.environ.get("FAKE_CODE", f"print('call {n}')")
            call = f"call-{turn_id}-{n}"
            tool = ask(call, "item/tool/call", {
                "threadId": thread_id, "turnId": turn_id, "callId": call,
                "tool": "run_code", "arguments": {"code": code}}, interrupt=interrupts[turn_id])
            if tool is None:
                stopped_workers[turn_id].set()
                return
            log({"tool_answers": [item.get("text") for item in tool["result"]["contentItems"]]})
            read_steered(call)
        send({"method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "completedAtMs": 1,
              "item": {"type": "agentMessage", "id": f"m{turns_started}", "text": f"{calls} calls made."}}})
        if os.environ.get("FAKE_TOOL_USAGE") == "1":
            send_usage(thread_id, turn_id, 1200 * calls, 60 * calls, 1200, 60)
        while True:
            with steer_lock:
                if not steered:
                    steerable = None
                    break
            read_steered("answer")
        send({"method": "turn/completed", "params": {"threadId": thread_id,
              "turn": {"id": turn_id, "status": "completed", "items": []}}})
        return
    if mode == "crash":
        sys.stderr.write("fatal: out of memory, token sk-ant-api03-abcdefghijklmnopqrstuvwxyz\n")
        sys.stderr.flush()
        os._exit(3)
    if mode == "compaction":
        # As the app-server schema has it: a `contextCompaction` item (id only), then the
        # deprecated `thread/compacted` notification for the same compaction.
        item = {"type": "contextCompaction", "id": "cc-1"}
        send({"method": "item/started", "params": {"threadId": thread_id, "turnId": turn_id, "item": item}})
        send({"method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "item": item}})
        send({"method": "thread/compacted", "params": {"threadId": thread_id, "turnId": turn_id}})
    strict = os.environ.get("FAKE_STRICT") == "1"
    ids = (f"s-1-{turn_id}", f"s-2-{turn_id}") if strict else ("s-1", "s-2")
    dropped = interrupts.get(turn_id) if strict else None
    approval = ask(ids[0], "item/commandExecution/requestApproval",
                   {"threadId": thread_id, "turnId": turn_id, "itemId": "i1", "command": "rm -rf /"},
                   interrupt=dropped)
    if approval is None:
        return
    log({"approval_answer": approval})
    tool = ask(ids[1], "item/tool/call", {"threadId": thread_id, "turnId": turn_id, "callId": "call-1",
                                         "tool": "run_code", "arguments": {"code": os.environ.get(
                       "FAKE_CODE", "total = 3 + 5\nprint('total', total)\ntotal")}},
               interrupt=dropped)
    if tool is None:
        return
    log({"tool_answer": tool})
    text = tool["result"]["contentItems"][0]["text"]
    send({"method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "completedAtMs": 1,
          "item": {"type": "agentMessage", "id": "m1", "text": f"Instruction \"{prompt}\". I got:\n{text}"}}})
    send({"method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "completed", "items": []}}})


def send_usage(thread_id, turn_id, total_input, total_output, last_input, last_output):
    send({"method": "thread/tokenUsage/updated", "params": {
        "threadId": thread_id, "turnId": turn_id, "tokenUsage": {
            "total": {"inputTokens": total_input, "outputTokens": total_output},
            "last": {"inputTokens": last_input, "outputTokens": last_output},
        },
    }})


def debug_models():
    if os.environ.get("FAKE_MODELS") == "fail":
        sys.stderr.write("catalog unavailable\n")
        raise SystemExit(1)
    print(json.dumps({"models": [
        {"slug": "gpt-test", "display_name": "Test", "visibility": "list",
         "context_window": 272000, "max_context_window": 872000, "effective_context_window_percent": 95,
         "multi_agent_version": "v2", "multi_agent_reasoning_effort": "xhigh"},
        {"slug": "gpt-hears", "display_name": "Hears", "visibility": "list",
         "input_modalities": ["text", "image", "audio"]},
        {"slug": "gpt-mini", "multi_agent_version": "v1"},
    ]}))


def search_mcp_servers():
    path = Path(os.environ["CODEX_HOME"]) / "config.toml"
    if not path.exists():
        return {}
    import tomllib

    servers = tomllib.loads(path.read_text()).get("mcp_servers", {})
    keep = os.environ.get("FAKE_WEB_MCP_KEEP")
    for name, server in servers.items():
        server.setdefault("enabled", True)
    for flag, argument in zip(sys.argv, sys.argv[1:]):
        if flag == "-c" and argument.startswith("mcp_servers="):
            for name, settings in tomllib.loads(argument)["mcp_servers"].items():
                if name != keep:
                    servers[name].update(settings)
    return servers


def main():
    global signed_in, raw_events, turns_started, tools_sent, threads_started, current_thread, steerable
    if sys.argv[1:3] == ["debug", "models"]:
        debug_models()
        return
    if os.environ.get("FAKE_TURN") == "stdout_banner":
        print("Update available" + "x" * 250 + "TRUNCATED", flush=True)
    log({"argv": sys.argv[1:], "codex_home": os.environ.get("CODEX_HOME")})
    if os.environ.get("FAKE_LIFETIME"):
        threading.Timer(float(os.environ["FAKE_LIFETIME"]), lambda: os._exit(7)).start()
    for line in sys.stdin:
        message = json.loads(line)
        log({"received": message})
        if "method" not in message:  # answer to one of our requests
            if message.get("id") in abandoned:
                log({"late_answer": message.get("id")})
            slot = waiting.get(message.get("id"))
            if slot:
                slot[1] = message
                slot[0].set()
            continue
        method, request_id, params = message["method"], message.get("id"), message.get("params") or {}
        if request_id is None:
            continue
        if method == "initialize":
            version = os.environ.get("FAKE_VERSION", "0.164.0")
            send({"id": request_id, "result": {"userAgent": f"fake/{version} (test)", "codexHome": os.environ.get("CODEX_HOME")}})
        elif method == "account/read":
            send({"id": request_id, "result": account()})
        elif method == "account/login/start" and params.get("type") == "chatgptDeviceCode":
            send({"id": request_id, "result": {"type": "chatgptDeviceCode", "loginId": "L1",
                                               "verificationUrl": "https://auth.openai.com/codex/device",
                                               "userCode": "FAKE-CODE"}})
            kept = keep_login()
            signed_in = kept is None
            send({"method": "account/login/completed", "params": {"loginId": "L1", "success": kept is None, "error": kept}})
        elif method == "account/login/start" and os.environ.get("FAKE_ECHO_LOGIN") == "1":
            token = params.get("accessToken")
            sys.stderr.write(f"diagnostic: login refused for {token}\n")
            sys.stderr.flush()
            send({"id": request_id, "error": {"code": -32600, "message": f"invalid token {token}"}})
        elif method == "account/login/start":
            send({"id": request_id, "result": {"type": "chatgpt", "loginId": "L1",
                                               "authUrl": "https://auth.openai.com/oauth/authorize?state=x"}})
            kept = keep_login()
            signed_in = kept is None
            send({"method": "account/login/completed", "params": {"loginId": "L1", "success": kept is None, "error": kept}})
        elif method == "config/read" and (web_search or side_question):
            servers = search_mcp_servers()
            log({"search_mcp_servers": servers})
            send({"id": request_id, "result": {"config": {
                "web_search": "live" if web_search else "disabled", "sandbox_mode": "read-only",
                "approval_policy": "never", "mcp_servers": servers,
            }}})
        elif method == "thread/start":
            if (web_search or side_question) and any(server["enabled"] for server in search_mcp_servers().values()):
                send({"id": request_id, "error": {"code": -32603, "message": "MCP server still enabled"}})
                continue
            raw_events = params.get("experimentalRawEvents") is True
            # Like Codex, a new thread lists its tools again before its first turn.
            tools_sent = False
            threads_started += 1
            current_thread = f"T{threads_started}"
            result = {"thread": {"id": current_thread}}
            if model := os.environ.get("FAKE_THREAD_MODEL"):
                result["model"] = model
            if os.environ.get("FAKE_TURN") == "plan":
                result["model"] = "codex-fake"
            send({"id": request_id, "result": result})
        elif method == "thread/inject_items":
            if os.environ.get("FAKE_INJECT_FAIL") == "1":
                send({"id": request_id, "error": {"code": -32600, "message": "items[0] is not a valid response item"}})
                continue
            # Like Codex: the thread lists its tools then, before its first turn.
            if raw_events and not tools_sent and os.environ.get("FAKE_TOOLS", "ok") != "none":
                tools_sent = True
                send({"method": "rawResponseItem/completed", "params": {"threadId": params["threadId"], "item": tool_list()}})
            for item in params["items"]:
                send({"method": "rawResponseItem/completed", "params": {"threadId": params["threadId"], "item": item}})
            send({"id": request_id, "result": {}})
        elif method == "thread/read" and os.environ.get("FAKE_CONFIGURED_MODEL"):
            send({"id": request_id, "result": {"thread": {"id": current_thread,
                  "model": os.environ["FAKE_CONFIGURED_MODEL"],
                  "reasoningEffort": os.environ.get("FAKE_CONFIGURED_EFFORT")}}})
        elif method == "turn/start":
            strict = os.environ.get("FAKE_STRICT") == "1"
            if strict and pending_requests():
                log({"turn_refused_pending": pending_requests()})
                send({"id": request_id, "error": {"code": -32600,
                      "message": f"requests still pending: {pending_requests()}"}})
                continue
            turns_started += 1
            numbered = os.environ.get("FAKE_TURN") in ("tools", "hang_once") or strict
            turn_id = f"U{turns_started}" if numbered else "U1"
            interrupts[turn_id] = threading.Event()
            stopped_workers[turn_id] = threading.Event()
            steerable = turn_id
            send({"id": request_id, "result": {"turn": {"id": turn_id, "status": "inProgress", "items": []}}})
            if os.environ.get("FAKE_CONFIGURED_MODEL"):
                send({"method": "turn/started", "params": {"threadId": current_thread,
                      "turn": {"id": turn_id, "status": "inProgress", "items": []}}})
            prompt = params["input"][0]["text"]
            threading.Thread(target=run_turn, args=(current_thread, turn_id, prompt), daemon=True).start()
        elif method == "turn/steer" and os.environ.get("FAKE_TURN") == "tools":
            with steer_lock:
                running = steerable is not None and params.get("expectedTurnId") == steerable
                if running:
                    steered.append(params["input"][0]["text"])
            if running:
                send({"id": request_id, "result": {"turnId": steerable}})
            else:
                send({"id": request_id, "error": {"code": -32600, "message": "no active turn to steer"}})
        elif method == "turn/steer":
            turn_id = f"U{turns_started}" if os.environ.get("FAKE_STRICT") == "1" else "U1"
            if params.get("threadId") != current_thread or params.get("expectedTurnId") != turn_id:
                send({"id": request_id, "error": {"code": -32602, "message": "unexpected turn"}})
                continue
            send({"id": request_id, "result": {"turnId": turn_id}})
            send({"method": "turn/completed", "params": {"threadId": current_thread,
                  "turn": {"id": turn_id, "status": "completed", "items": []}}})
        elif method == "turn/interrupt" and os.environ.get("FAKE_TURN") == "tools":
            turn_id = params["turnId"]
            send({"id": request_id, "result": {}})
            with steer_lock:
                steerable = None
                if steered:
                    log({"steer_dropped": list(steered)})
                    steered.clear()
            interrupts[turn_id].set()
            # The worker sees the interruption before the turn is said complete.
            log({"worker_stopped": turn_id, "seen": stopped_workers[turn_id].wait(5)})
            if os.environ.get("FAKE_CALL_AT_INTERRUPT") == "1":
                send({"id": "late-call", "method": "item/tool/call", "params": {
                    "threadId": current_thread, "turnId": turn_id, "callId": "late-call",
                    "tool": "run_code", "arguments": {"code": "print('late')"}}})
            send({"method": "turn/completed", "params": {"threadId": current_thread,
                  "turn": {"id": turn_id, "status": "interrupted", "items": []}}})
        elif method == "turn/interrupt" and os.environ.get("FAKE_TURN") == "hang_once":
            send({"id": request_id, "result": {}})
            send({"method": "turn/completed", "params": {"threadId": current_thread, "turn": {
                "id": params["turnId"], "status": "interrupted", "items": []}}})
        elif method == "turn/interrupt" and os.environ.get("FAKE_STRICT") == "1":
            turn_id = params["turnId"]
            send({"id": request_id, "result": {}})
            if turn_id in interrupts:
                interrupts[turn_id].set()
            # Its pending request is dropped before the turn is said complete.
            for _ in range(100):
                if not pending_requests():
                    break
                time.sleep(0.05)
            send({"method": "turn/completed", "params": {"threadId": current_thread, "turn": {
                "id": turn_id, "status": "interrupted", "items": []}}})
        elif method == "turn/interrupt":
            send({"id": request_id, "result": {}})
            if params.get("turnId") in interrupts:
                interrupts[params["turnId"]].set()
            mode = os.environ.get("FAKE_TURN")
            if mode in ("settle-completed", "settle-interrupted"):
                for turn, tokens in (("older-turn", 1000), ("U1", 12)):
                    send({"method": "thread/tokenUsage/updated", "params": {
                        "threadId": current_thread, "turnId": turn, "tokenUsage": {
                            "last": {"inputTokens": tokens, "outputTokens": 3}}}})
            if mode == "settle-cumulative":
                send_usage(current_thread, "U1", 20, 5, 8, 2)
                send_usage(current_thread, "U1", 12, 3, 12, 3)
                send_usage(current_thread, "U1", 20, 5, 8, 2)
            terminal = "completed" if mode in ("settle-completed", "settle-cumulative") else "interrupted"
            send({"method": "turn/completed", "params": {"threadId": current_thread, "turn": {"id": "U1", "status": terminal, "items": []}}})
        else:
            send({"id": request_id, "error": {"code": -32601, "message": f"unknown {method}"}})


if __name__ == "__main__":
    main()
