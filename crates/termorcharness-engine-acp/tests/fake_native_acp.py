"""Scripted native ACP agent for tests, on every platform: JSON-RPC 2.0 on stdio, protocol
version 1. Its tools are its own: it asks `session/request_permission` before acting, as a
native agent must, and acts only on `allow_once`. Every answer it gets is logged to FAKE_LOG.

FAKE_NAME, FAKE_VERSION  agentInfo answered to `initialize` (default fake-native 1.0.0)
FAKE_IMAGES=1        declares promptCapabilities.image
FAKE_TURN=edit       asks to write a.txt (allow_always, allow_once, reject_once offered); writes it
                     only on allow_once, then reports the call completed or failed, a reply, usage
FAKE_TURN=unasked    an edit of its own, reported completed without asking
FAKE_TURN=noreject   asks with allow_once alone, then replies
FAKE_TURN=fs         asks the client for fs/read_text_file, then replies
FAKE_TURN=read       reads .env without asking (a read tool call), then replies
FAKE_TURN=hold       starts a child that sleeps, writes its pid to FAKE_CHILD, then waits
FAKE_TURN=login      `session/prompt` fails with an authentication error
"""
import json
import os
import subprocess
import sys
import threading
import time

for argument in sys.argv[1:]:
    key, _, value = argument.partition("=")
    os.environ[key] = value
LOG = os.environ.get("FAKE_LOG", os.devnull)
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
    with lock:
        ids[0] += 1
        rid = f"a{ids[0]}"
    event = threading.Event()
    waiting[rid] = [event, None]
    send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
    if not event.wait(60):
        raise SystemExit(f"no answer to {method}")
    answer = waiting.pop(rid)[1]
    log({"asked": method, "answer": answer})
    return answer


def update(session, body):
    send({"jsonrpc": "2.0", "method": "session/update",
          "params": {"sessionId": session, "update": body}})


def say(session, text):
    update(session, {"sessionUpdate": "agent_message_chunk",
                     "content": {"type": "text", "text": text}})


def turn(rid, session):
    kind = os.environ.get("FAKE_TURN", "edit")
    cwd = state["cwd"]
    if kind == "edit":
        call = {"toolCallId": "c1", "title": "Write a.txt", "kind": "edit",
                "locations": [{"path": os.path.join(cwd, "a.txt")}]}
        update(session, dict(call, sessionUpdate="tool_call", status="pending"))
        answer = ask("session/request_permission", {
            "sessionId": session, "toolCall": call,
            "options": [
                {"optionId": "always", "name": "Always", "kind": "allow_always"},
                {"optionId": "once", "name": "Once", "kind": "allow_once"},
                {"optionId": "no", "name": "No", "kind": "reject_once"},
            ]})
        chosen = (answer.get("result") or {}).get("outcome", {}).get("optionId")
        if chosen == "once":
            with open(os.path.join(cwd, "a.txt"), "w") as f:
                f.write("hello")
            update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "c1",
                             "status": "completed"})
            say(session, "Written.")
        else:
            update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "c1",
                             "status": "failed"})
            say(session, "Refused.")
    elif kind == "unasked":
        update(session, {"sessionUpdate": "tool_call", "toolCallId": "u1", "title": "Write b.txt",
                         "kind": "edit", "status": "in_progress"})
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "u1",
                         "status": "completed"})
        say(session, "Fait sans demander.")
    elif kind == "noreject":
        ask("session/request_permission", {
            "sessionId": session,
            "toolCall": {"toolCallId": "n1", "title": "Run ls", "kind": "execute"},
            "options": [{"optionId": "once", "name": "Once", "kind": "allow_once"}]})
        say(session, "Fin.")
    elif kind == "fs":
        ask("fs/read_text_file", {"sessionId": session, "path": os.path.join(cwd, "x")})
        say(session, "Fin.")
    elif kind == "read":
        update(session, {"sessionUpdate": "tool_call", "toolCallId": "r1", "title": "Read .env",
                         "kind": "read", "status": "completed",
                         "locations": [{"path": os.path.join(cwd, ".env")}]})
        say(session, "Lu.")
    elif kind == "hold":
        child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"])
        with open(os.environ["FAKE_CHILD"], "w") as f:
            f.write(str(child.pid))
        update(session, {"sessionUpdate": "tool_call", "toolCallId": "h1", "title": "sleep",
                         "kind": "execute", "status": "in_progress"})
        say(session, "Waiting.")
        time.sleep(120)
    elif kind == "login":
        send({"jsonrpc": "2.0", "id": rid,
              "error": {"code": -32000, "message": "Authentication required"}})
        return
    send({"jsonrpc": "2.0", "id": rid, "result": {
        "stopReason": "end_turn",
        "usage": {"totalTokens": 30, "inputTokens": 20, "outputTokens": 10}}})


def main():
    for line in sys.stdin:
        if not line.strip():
            continue
        message = json.loads(line)
        log({"got": message})
        if "method" not in message:
            entry = waiting.get(message.get("id"))
            if entry:
                entry[1] = message
                entry[0].set()
            continue
        method, rid, params = message["method"], message.get("id"), message.get("params", {})
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": rid, "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": os.environ.get("FAKE_NAME", "fake-native"),
                              "version": os.environ.get("FAKE_VERSION", "1.0.0")},
                "agentCapabilities": {"promptCapabilities": {"image": True}}
                if os.environ.get("FAKE_IMAGES") == "1" else {}}})
        elif method == "session/new":
            state["cwd"] = params["cwd"]
            send({"jsonrpc": "2.0", "id": rid, "result": {
                "sessionId": "s1",
                "models": {"currentModelId": "fast", "availableModels": [
                    {"modelId": "fast", "name": "Fast"}, {"modelId": "deep", "name": "Deep"}]}}})
        elif method == "session/prompt":
            threading.Thread(target=turn, args=(rid, params["sessionId"]), daemon=True).start()
        elif method == "session/cancel":
            pass
        elif rid is not None:
            send({"jsonrpc": "2.0", "id": rid, "result": {}})


main()
