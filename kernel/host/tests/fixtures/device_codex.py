"""A local stand-in for the Codex CLI app-server, with no network code."""
import json
import os
from pathlib import Path
import sys
import time

if "--version" in sys.argv:
    print("codex-cli @CODEX_VERSION@")
    raise SystemExit(0)
if sys.argv[1:3] == ["debug", "models"]:
    print(json.dumps({"models": [{"slug": "fixture"}]}))
    raise SystemExit(0)

home = Path(os.environ["CODEX_HOME"])
auth_file = home / "auth.json"
runtime = home.name == "engine"
private = Path("@PRIVATE_PATH@")
authenticated = False
ACCESS = "fixture-device-access"
REFRESH = "fixture-device-refresh"
CODE = "FIXTURE-CODE"
history = []
thread = None


def write(value):
    print(json.dumps(value), flush=True)


def reply(request_id, result):
    write({"jsonrpc": "2.0", "id": request_id, "result": result})


def notify(method, params):
    write({"jsonrpc": "2.0", "method": method, "params": params})


def witness(**fields):
    with (home / "fixture-log.jsonl").open("a") as log:
        log.write(json.dumps(fields) + "\n")


def cannot_read(path):
    try:
        path.read_bytes()
    except (FileNotFoundError, PermissionError):
        return True
    return False


for line in sys.stdin:
    call = json.loads(line)
    method = call.get("method")
    request_id = call.get("id")
    params = call.get("params") or {}
    if request_id is None:
        continue
    if method == "initialize":
        reply(request_id, {"userAgent": "fake/@CODEX_VERSION@ (test)", "codexHome": str(home)})
    elif method == "account/read":
        signed_in = authenticated or (not runtime and auth_file.is_file())
        account = {"type": "chatgpt", "email": "fixture-codex@example.test", "planType": "plus"}
        reply(request_id, {"account": account if signed_in else None, "requiresOpenaiAuth": True})
    elif method == "account/login/start":
        if runtime:
            assert params.get("type") == "chatgptAuthTokens"
            assert params.get("accessToken") == ACCESS
            assert params.get("chatgptAccountId") == "fixture-codex-account"
            assert REFRESH not in json.dumps(params)
            isolated = cannot_read(private) and cannot_read(home.parent / "auth.json")
            witness(access_only=True, isolated=isolated, ephemeral=not auth_file.exists())
            assert isolated and not auth_file.exists()
            authenticated = True
            reply(request_id, {"type": "chatgptAuthTokens"})
        else:
            assert params.get("type") == "chatgptDeviceCode"
            witness(device=True, host=private.is_file())
            reply(request_id, {"type": "chatgptDeviceCode", "loginId": "fixture-login",
                  "verificationUrl": "https://example.test/device", "userCode": CODE})
            until = time.monotonic() + 10
            while not (home / "fixture-authorized").exists():
                assert time.monotonic() < until, "the test never authorized the device"
                time.sleep(0.01)
            auth_file.write_text(json.dumps({"auth_mode": "chatgpt", "tokens": {
                "access_token": ACCESS, "refresh_token": REFRESH, "account_id": "fixture-codex-account",
            }}))
            notify("account/login/completed", {"loginId": "fixture-login", "success": True})
    elif method == "thread/start":
        assert runtime and authenticated
        thread = f"fixture-thread-{os.getpid()}"
        history = []
        reply(request_id, {"thread": {"id": thread}, "model": "fixture"})
    elif method == "turn/start":
        assert runtime and authenticated and thread == params["threadId"]
        history.append(params["input"][0]["text"].splitlines()[-1])
        turn_id = f"fixture-turn-{len(history)}"
        context = {"threadId": thread, "turnId": turn_id}
        witness(thread=thread, history=history)
        reply(request_id, {"turn": {"id": turn_id, "status": "inProgress", "items": []}})
        notify("rawResponseItem/completed", {**context, "item": {
            "type": "additional_tools", "id": "tools", "role": "developer",
            "tools": [{"type": "namespace", "name": "functions", "description": "", "tools": [
                {"type": "custom", "name": "exec",
                 "description": "### `apply_patch`\nA tool.\n### `run_code`\nA tool.\n"},
                {"type": "function", "name": "wait"},
            ]}],
        }})
        notify("item/completed", {**context, "item": {
            "type": "agentMessage", "id": "answer", "text": "; ".join(history),
        }})
        notify("turn/completed", {"threadId": thread,
               "turn": {"id": turn_id, "status": "completed", "items": []}})
    else:
        reply(request_id, {})
