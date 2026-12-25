"""Scripted ACP agent for tests: JSON-RPC 2.0 on stdio, protocol version 1. It starts
the MCP servers of `session/new` over stdio, as an agent must, and plays one turn per
`session/prompt` from FAKE_TURN. Every message it receives and every answer it gets
is logged to FAKE_LOG (none if unset), one JSON object per line.

FAKE_NAME, FAKE_VERSION  agentInfo answered to `initialize`
FAKE_SYSTEM_PROMPT=1     declares sessionCapabilities.systemPrompt
FAKE_IMAGES=1            declares promptCapabilities.image
FAKE_MODELS=1            declares a model option and a `plan` mode in `session/new`
FAKE_REFUSE_MODEL=m      `session/set_config_option` and `session/set_model` refuse the model m
FAKE_HOLD_MODEL=m        delay acknowledging m until the file `<FAKE_LOG>.model-release` exists
FAKE_RESOLVE_MODEL=m:n   resolve a request for m to n in the config option acknowledgement
FAKE_TURN=tool           permission for run_code, one run_code through MCP, a reply, usage
FAKE_TURN=client         an edit and a command of its own, through fs/* and terminal/*
FAKE_TURN=own            a tool of its own that edits without orcharness
FAKE_TURN=fetch          asks permission to fetch a page
FAKE_TURN=text           a reply only
FAKE_TURN=wait           a reply once the file FAKE_RELEASE (default `<FAKE_LOG>.release`) exists,
                         or "Not released." after FAKE_WAIT_MAX seconds (default 30)
FAKE_TURN=hold           one run_code that writes its kernel's pid to kernel.pid, then sleeps
FAKE_TURN=code           one run_code of the cell in the file FAKE_CODE, its output as the reply
FAKE_TURN=crash          the first time, dies mid-turn (code 3, a secret on stderr); then a reply
FAKE_TURN=quota          when the file FAKE_QUOTA exists (default `exhausted` in the agent's folder),
                         one run_code that writes partial.txt, then the file is removed and
                         `session/prompt` fails with a weekly limit: the account used up once;
                         otherwise one run_code that copies partial.txt to done.txt, a reply
FAKE_TURN=stream         a text chunk every 0.1 s for FAKE_FOR seconds (default 2.5), then a reply
FAKE_TURN=stream_then_silent  as stream, then nothing more (until cancelled)
FAKE_TURN=noise          for FAKE_FOR seconds, every 0.05 s, updates that are not this session's model
                         producing (usage, mode, commands, plan, a tool call's progress, another
                         session's text, an empty text chunk, a repeated tool call, an unknown
                         notification), then nothing more
FAKE_COST               the cost of each turn: `usage_update` of FAKE_TURN=tool then gives the session's
                        whole cost so far, in FAKE_CURRENCY (default USD)
FAKE_TOTALS             instead, the session's whole cost after each turn in turn (`10,8,11`), in USD;
                        several reports in one turn are split by `/` (`10,11/10`)
FAKE_LOAD=1             declares loadSession; `session/load` replays the session (a message of each
                        side, its usage without a cost, as OpenCode 2.2.6 replays) then answers; the
                        session's cost so far is then FAKE_LOAD_COST (default 0.5 USD); the
                        session `gone` is refused, as one OpenCode no longer has; with
                        FAKE_LOAD_FAIL_ONCE=1 the first load of the process fails, a later one works
FAKE_NEW=silent         `session/new` is never answered
FAKE_SESSION_ID          session identifier reported by `session/new` (default S1)
FAKE_KILL_HOST=1         kill the test daemon on the first `session/prompt`
FAKE_KILL_HOST_ON_MODEL=m     kill the test daemon before acknowledging model m
FAKE_KILL_HOST_ON_PROMPT=text kill the test daemon when it receives a prompt with this text
FAKE_LIFETIME           seconds after which the agent exits by itself, whatever the client waits for
FAKE_PID                a file the agent writes its pid to when it starts
FAKE_BROKEN             a file which, when it exists, makes the agent die at `initialize` (code 4)
"""
import json
import os
import signal
import subprocess
import sys
import threading
import time

# Settings come from the environment, or as KEY=VALUE arguments (a registry entry's).
for argument in sys.argv[1:]:
    key, _, value = argument.partition("=")
    os.environ[key] = value
LOG = os.environ.get("FAKE_LOG", os.devnull)
if os.environ.get("FAKE_PID"):
    with open(os.environ["FAKE_PID"], "w") as f:
        f.write(str(os.getpid()))
lock = threading.Lock()
waiting = {}
ids = [0]
state = {}


def log(entry):
    with lock, open(LOG, "a") as f:
        f.write(json.dumps(entry) + "\n")


def send(message):
    with lock:
        sys.stdout.write(json.dumps(message) + "\n")
        sys.stdout.flush()


def ask(method, params):
    """Agent -> client request; blocks until the client answers."""
    with lock:
        ids[0] += 1
        rid = f"a{ids[0]}"
    event = threading.Event()
    waiting[rid] = [event, None]
    send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
    if not event.wait(60):
        raise SystemExit(f"no answer to {method}")
    answer = waiting.pop(rid)[1]
    log({"asked": method, "params": params, "answer": answer})
    return answer


def update(session, update):
    send({"jsonrpc": "2.0", "method": "session/update",
          "params": {"sessionId": session, "update": update}})


class Mcp:
    """A stdio MCP client, as the agent runs it."""

    def __init__(self, server):
        env = dict(os.environ)
        env.update({v["name"]: v["value"] for v in server.get("env", [])})
        self.process = subprocess.Popen([server["command"]] + server["args"], env=env,
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.next = 0
        self.call("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                 "clientInfo": {"name": "fake", "version": "0"}})
        self.write({"jsonrpc": "2.0", "method": "notifications/initialized"})
        log({"tools_list": self.call("tools/list", {})})

    def write(self, message):
        self.process.stdin.write((json.dumps(message) + "\n").encode())
        self.process.stdin.flush()

    def call(self, method, params):
        self.next += 1
        self.write({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params})
        line = self.process.stdout.readline()
        if not line:
            raise SystemExit("MCP server closed")
        return json.loads(line)


def text(session, words):
    update(session, {"sessionUpdate": "agent_message_chunk", "messageId": "m1",
                     "content": {"type": "text", "text": words}})


def turn(rid, params):
    session = params["sessionId"]
    kind = os.environ.get("FAKE_TURN", "text")
    cwd = state["cwd"]
    usage = None
    if kind in ("tool", "protected"):
        update(session, {"sessionUpdate": "agent_thought_chunk",
                         "content": {"type": "text", "text": "The kernel computes."}})
        call = {"toolCallId": "t1", "title": "run_code", "kind": "other", "status": "pending"}
        update(session, dict(call, sessionUpdate="tool_call"))
        ask("session/request_permission", {"sessionId": session, "toolCall": call, "options": [
            {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
            {"optionId": "reject", "name": "Reject", "kind": "reject_once"}]})
        code = "orcharness.write_file('hello.txt', 'bonjour\\n')\nprint(6 * 7)"
        if kind == "protected":
            code = "orcharness.write_file('.github/test.txt', 'approved')\n" + code
        result = state["mcp"].call("tools/call", {"name": "run_code", "arguments": {"code": code}})
        log({"tool_result": result})
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed"})
        text(session, "Result: " + result["result"]["content"][0]["text"].split("\n")[0])
        used = {"sessionUpdate": "usage_update", "used": 1200, "size": 200000}
        if os.environ.get("FAKE_TOTALS"):
            turns = [[float(t) for t in turn.split("/")] for turn in os.environ["FAKE_TOTALS"].split(",")]
            state["turns"] = state.get("turns", 0) + 1
            for total in turns[state["turns"] - 1][:-1]:
                update(session, dict(used, cost={"amount": total, "currency": "USD"}))
            used["cost"] = {"amount": turns[state["turns"] - 1][-1], "currency": "USD"}
        elif os.environ.get("FAKE_COST"):
            state["cost"] = state.get("cost", 0.0) + float(os.environ["FAKE_COST"])
            used["cost"] = {"amount": state["cost"],
                            "currency": os.environ.get("FAKE_CURRENCY", "USD")}
        update(session, used)
        usage = {"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}
    elif kind == "client":
        file = os.environ.get("FAKE_WRITE_PATH", "notes/n.txt")
        edit = {"toolCallId": "e1", "title": f"Edit {file}", "kind": "edit", "status": "pending"}
        update(session, dict(edit, sessionUpdate="tool_call"))
        ask("session/request_permission", {"sessionId": session, "toolCall": edit, "options": [
            {"optionId": "yes", "name": "Yes", "kind": "allow_once"}]})
        ask("fs/write_text_file", {"sessionId": session, "path": os.path.join(cwd, file),
                                   "content": "été\n"})
        ask("fs/read_text_file", {"sessionId": session, "path": os.path.join(cwd, file)})
        ask("fs/read_text_file", {"sessionId": session, "path": os.path.join(cwd, ".git", "config")})
        ask("fs/read_text_file", {"sessionId": session, "path": "/etc/hosts"})
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "e1", "status": "completed"})
        run = {"toolCallId": "x1", "title": "sh", "kind": "execute", "status": "pending"}
        update(session, dict(run, sessionUpdate="tool_call"))
        created = ask("terminal/create", {"sessionId": session, "command": "sh",
                                          "args": ["-c", "echo outside; echo error >&2; exit 3"],
                                          "env": [{"name": "ORCHARNESS_KERNEL_FAKE", "value": "1"}]})
        if "result" in created:
            tid = created["result"]["terminalId"]
            ask("terminal/output", {"sessionId": session, "terminalId": tid})
            ask("terminal/wait_for_exit", {"sessionId": session, "terminalId": tid})
            ask("terminal/release", {"sessionId": session, "terminalId": tid})
            update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "x1", "status": "completed"})
        else:
            update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "x1", "status": "failed"})
        text(session, "Fait.")
    elif kind == "wait":
        update(session, {"sessionUpdate": "agent_thought_chunk",
                         "content": {"type": "text", "text": "Waiting."}})
        release = os.environ.get("FAKE_RELEASE", LOG + ".release")
        # A finite wait of its own: a client that never sees its stop fails, it does not hang.
        until = time.monotonic() + float(os.environ.get("FAKE_WAIT_MAX", "30"))
        while not os.path.exists(release) and time.monotonic() < until:
            time.sleep(0.05)
        text(session, "Released." if os.path.exists(release) else "Not released.")
    elif kind in ("stream", "stream_then_silent", "noise"):
        # A finite time of its own, whatever the client does.
        until = time.monotonic() + float(os.environ.get("FAKE_FOR", "2.5"))
        if kind == "noise":
            while time.monotonic() < until and not state.get("cancelled"):
                update(session, {"sessionUpdate": "usage_update", "used": 10, "size": 200000})
                update(session, {"sessionUpdate": "current_mode_update", "currentModeId": "build"})
                update(session, {"sessionUpdate": "available_commands_update", "availableCommands": []})
                update(session, {"sessionUpdate": "plan", "entries": []})
                update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "n1",
                                 "status": "in_progress"})
                text("S0", "another session")
                text(session, "")
                update(session, {"sessionUpdate": "tool_call", "toolCallId": "n1", "title": "noise",
                                 "kind": "other", "status": "pending"})
                send({"jsonrpc": "2.0", "method": "made/up", "params": {"sessionId": session}})
                time.sleep(0.05)
            log({"noise_ended": True})
            return
        while time.monotonic() < until and not state.get("cancelled"):
            text(session, ".")
            time.sleep(0.1)
        log({"activity_ended": True})
        if kind == "stream_then_silent" or state.get("cancelled"):
            return
        update(session, {"sessionUpdate": "agent_message_chunk", "messageId": "m2",
                         "content": {"type": "text", "text": "Answer after a long stream."}})
    elif kind == "hold":
        call = {"toolCallId": "h1", "title": "run_code", "kind": "other", "status": "pending"}
        update(session, dict(call, sessionUpdate="tool_call"))
        code = ("import os, time\nopen('kernel.pid', 'w').write(str(os.getpid()))\n"
                "time.sleep(600)")
        state["mcp"].call("tools/call", {"name": "run_code", "arguments": {"code": code}})
        text(session, "Done.")
    elif kind == "code":
        call = {"toolCallId": "c1", "title": "run_code", "kind": "other", "status": "pending"}
        update(session, dict(call, sessionUpdate="tool_call"))
        with open(os.environ["FAKE_CODE"]) as f:
            code = f.read()
        result = state["mcp"].call("tools/call", {"name": "run_code", "arguments": {"code": code}})
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed"})
        text(session, " ".join(part.get("text", "") for part in result["result"]["content"]))
    elif kind == "quota":
        marker = os.environ.get("FAKE_QUOTA") or os.path.join(os.getcwd(), "exhausted")
        call = {"toolCallId": "q1", "title": "run_code", "kind": "other", "status": "pending"}
        update(session, dict(call, sessionUpdate="tool_call"))
        if os.path.exists(marker):
            code = "orcharness.write_file('partial.txt', 'half\\n')\nprint('written')"
            state["mcp"].call("tools/call", {"name": "run_code", "arguments": {"code": code}})
            update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "q1", "status": "completed"})
            os.remove(marker)
            send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32603,
                  "message": "You've hit your weekly limit · resets Nov 30, 4am"}})
            return
        code = ("text = open('partial.txt').read()\n"
                "orcharness.write_file('done.txt', text + 'fin\\n')\nprint(text.strip())")
        result = state["mcp"].call("tools/call", {"name": "run_code", "arguments": {"code": code}})
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "q1", "status": "completed"})
        text(session, "Resumed: " + result["result"]["content"][0]["text"].split("\n")[0])
    elif kind == "crash" and not os.path.exists(LOG + ".crashed"):
        open(LOG + ".crashed", "w").close()
        text(session, "Je commence…")
        sys.stderr.write("fake-acp: starting the turn\n")
        sys.stderr.write("fake-acp: out of memory, token sk-ant-api03-abcdefghijklmnopqrstuvwxyz\n")
        sys.stderr.flush()
        os._exit(3)
    elif kind == "own":
        edit = {"toolCallId": "o1", "title": "Edit a.txt", "kind": "edit", "status": "pending"}
        update(session, dict(edit, sessionUpdate="tool_call"))
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "o1", "status": "completed"})
        text(session, "Edited it myself.")
        usage = {"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}
    elif kind == "fetch":
        fetch = {"toolCallId": "f1", "title": "Fetch example.com", "kind": "fetch", "status": "pending"}
        update(session, dict(fetch, sessionUpdate="tool_call"))
        ask("session/request_permission", {"sessionId": session, "toolCall": fetch, "options": [
            {"optionId": "yes", "name": "Yes", "kind": "allow_once"},
            {"optionId": "no", "name": "No", "kind": "reject_once"}]})
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "f1", "status": "failed"})
        text(session, "No network.")
    else:
        text(session, "Bonjour.")
    result = {"stopReason": "end_turn"}
    if usage:
        result["usage"] = usage
    send({"jsonrpc": "2.0", "id": rid, "result": result})


def handle(message):
    method, rid, params = message.get("method"), message.get("id"), message.get("params", {})
    if method is None:
        if rid in waiting:
            waiting[rid][1] = message
            waiting[rid][0].set()
        return
    log({"received": method, "params": params})
    if method == "initialize":
        if os.environ.get("FAKE_BROKEN") and os.path.exists(os.environ["FAKE_BROKEN"]):
            sys.stderr.write("fake-acp: cannot start, broken install\n")
            sys.stderr.flush()
            os._exit(4)
        try:
            os.listdir(os.path.expanduser("~"))
            log({"home_readable": True})
        except OSError:
            log({"home_readable": False})
        capabilities = {"loadSession": os.environ.get("FAKE_LOAD") == "1", "promptCapabilities": {},
                        "mcpCapabilities": {"http": False, "sse": False}}
        if os.environ.get("FAKE_IMAGES") == "1":
            capabilities["promptCapabilities"] = {"image": True}
        if os.environ.get("FAKE_SYSTEM_PROMPT") == "1":
            capabilities["sessionCapabilities"] = {"systemPrompt": {}}
        send({"jsonrpc": "2.0", "id": rid, "result": {
            "protocolVersion": 1, "agentCapabilities": capabilities, "authMethods": [],
            "agentInfo": {"name": os.environ.get("FAKE_NAME", "fake-acp"),
                          "version": os.environ.get("FAKE_VERSION", "1.0.0")}}})
    elif method == "session/cancel":
        state["cancelled"] = True
    elif method == "session/new" and os.environ.get("FAKE_NEW") == "silent":
        log({"session_new_unanswered": rid})
    elif method == "session/new":
        state["cwd"] = params["cwd"]
        servers = params.get("mcpServers", [])
        if servers:
            state["mcp"] = Mcp(servers[0])
        result = {"sessionId": os.environ.get("FAKE_SESSION_ID", "S1")}
        if os.environ.get("FAKE_MODELS") == "1":
            result["modes"] = {"currentModeId": "build", "availableModes": [
                {"id": "build", "name": "Build"}, {"id": "plan", "name": "Plan"}]}
            result["configOptions"] = [{"id": "model", "name": "Model", "category": "model",
                                        "type": "select", "currentValue": "m1", "options": [
                {"value": "m1", "name": "Model one"}, {"value": "m2", "name": "Model two"}]}]
            state["model_option"] = result["configOptions"][0]
        if os.environ.get("FAKE_ZEN_MODELS") == "1":
            result["models"] = {"currentModelId": "opencode/savant-free", "availableModels": [
                {"modelId": "opencode/savant-free", "name": "Savant free"},
                {"modelId": "openrouter/other/model", "name": "Other"},
            ]}
        send({"jsonrpc": "2.0", "id": rid, "result": result})
    elif method == "session/load" and (params.get("sessionId") == "gone" or (
            os.environ.get("FAKE_LOAD_FAIL_ONCE") == "1" and not state.get("load_failed"))):
        state["load_failed"] = True
        send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32002, "message": "Session not found"}})
    elif method == "session/load" and os.environ.get("FAKE_LOAD") == "1":
        state["cwd"] = params["cwd"]
        servers = params.get("mcpServers", [])
        if servers:
            state["mcp"] = Mcp(servers[0])
        session = params["sessionId"]
        state["cost"] = float(os.environ.get("FAKE_LOAD_COST", "0.5"))
        update(session, {"sessionUpdate": "user_message_chunk",
                         "content": {"type": "text", "text": "Earlier question"}})
        update(session, {"sessionUpdate": "agent_message_chunk", "messageId": "old",
                         "content": {"type": "text", "text": "Earlier answer"}})
        update(session, {"sessionUpdate": "usage_update", "used": 900, "size": 200000})
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
    elif method in ("session/set_config_option", "session/set_model"):
        model = params.get("value", params.get("modelId"))
        if model == os.environ.get("FAKE_KILL_HOST_ON_MODEL"):
            os.kill(os.getppid(), signal.SIGKILL)
            os._exit(0)
        if model == os.environ.get("FAKE_REFUSE_MODEL"):
            send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32602, "message": "model not available"}})
            return
        if model == os.environ.get("FAKE_HOLD_MODEL"):
            deadline = time.monotonic() + 10
            while not os.path.exists(f"{LOG}.model-release") and time.monotonic() < deadline:
                time.sleep(0.01)
        result = {}
        if method == "session/set_config_option" and "model_option" in state:
            option = state["model_option"]
            alias, _, canonical = os.environ.get("FAKE_RESOLVE_MODEL", "").partition(":")
            option["currentValue"] = canonical if model == alias else model
            result["configOptions"] = [option]
        send({"jsonrpc": "2.0", "id": rid, "result": result})
    elif method == "session/set_mode":
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
    elif method == "session/prompt":
        if "model_option" in state:
            log({"prompt_model": state["model_option"]["currentValue"]})
        kill_on = os.environ.get("FAKE_KILL_HOST_ON_PROMPT")
        if os.environ.get("FAKE_KILL_HOST") == "1" or (kill_on and
                kill_on in params["prompt"][-1].get("text", "").splitlines()):
            os.kill(os.getppid(), signal.SIGKILL)
            os._exit(0)
        def play():
            try:
                turn(rid, params)
            except Exception as error:  # a broken script fails the turn, not the test's patience
                send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32603, "message": repr(error)}})
        threading.Thread(target=play, daemon=True).start()
    elif rid is not None:
        send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": method}})


if os.environ.get("FAKE_LIFETIME"):
    threading.Timer(float(os.environ["FAKE_LIFETIME"]), lambda: os._exit(7)).start()
for line in sys.stdin:
    if line.strip():
        handle(json.loads(line))
