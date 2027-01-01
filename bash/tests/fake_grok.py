#!/usr/bin/env python3
"""A scripted `grok` (headless, one request per process). Next to it, optional:
`grok-command`: the command it asks for first;
`grok-replies.json`: what its first replies hold (`answer`, `command`), before the usual ones;
`grok-auth.log`: the login each request was given (`GROK_AUTH_PATH`);
`hang`: start a child, write both pids to `pids`, then hang (Stop must end both);
`stop-after-result`: signal Stop between the result and process exit;
`at-exit`: after its answer, append to `exits.jsonl` where it ran (process group,
session, terminal, the runner's), run the user's Claude Code `SessionEnd` hooks as
Grok does unless GROK_CLAUDE_HOOKS_ENABLED=0, then SIGTERM its own process group and
session, as a CLI that signals its ancestors at exit would.
"""
import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

here = Path(__file__).resolve().parent

if sys.argv[1:] == ["models"]:
    print("logged in with grok.com")
    print("* grok-fixture")
    raise SystemExit(0)


def option(name):
    return sys.argv[sys.argv.index(name) + 1]


assert option("--permission-mode") == "default"
assert option("--tools") == "orcharness_no_native"
system = Path(option("--agent")).read_text()
assert "permissionMode: plan" not in system
Path(__file__).with_name("grok-system.log").write_text(
    Path(option("--system-prompt-file")).read_text()
)
if (here / "hang").exists():
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"])
    (here / "pids").write_text(f"{os.getpid()} {child.pid} {os.getppid()}")
    time.sleep(120)
prompt = Path(option("--prompt-file")).read_text()
with open(here / "grok-prompts.jsonl", "a") as prompts:
    prompts.write(json.dumps(prompt) + "\n")
continued = '"role":"bash"' in prompt
with open(here / "grok-auth.log", "a") as logins:
    logins.write(os.environ["GROK_AUTH_PATH"] + "\n")
assert not (Path(os.environ["GROK_HOME"]) / "auth.json").exists()
catalog = Path(os.environ["GROK_HOME"]) / "models_cache.json"
catalog.write_text(json.dumps({"models": {"grok-fixture": {"info": {
    "id": "grok-fixture", "context_window": 256000, "context_windows": [256000, 500000]
}}}}))
print(json.dumps({"type": "system", "apiKeySource": "oauth", "tools": [],
                  "mcp_servers": [], "model": "grok-fixture"}))
command = here / "grok-command"
command = command.read_text() if command.exists() else "printf 'GROK_OK\\n' > grok.txt"
action = {
    "answer": "GROK_OK" if continued else "",
    "command": "" if continued else command,
    "description": "" if continued else "Write the witness",
}
replies = here / "grok-replies.json"
if replies.exists() and (scripted := json.loads(replies.read_text())):
    action = {"answer": "", "command": "", "description": ""} | scripted[0]
    replies.write_text(json.dumps(scripted[1:]))
print(json.dumps({"type": "result", "uuid": "second" if continued else "first",
    "usage": {"input_tokens": 7003 if continued else 1000, "output_tokens": 35},
    "structured_output": action}))

sys.stdout.flush()
if (here / "stop-after-result").exists():
    time.sleep(0.2)
    (here / "stop").touch()
if (here / "at-exit").exists():
    try:
        os.close(os.open("/dev/tty", os.O_RDWR))
        tty = True
    except OSError:
        tty = False
    parent = os.getppid()
    with open(here / "exits.jsonl", "a") as log:
        log.write(json.dumps({
            "pid": os.getpid(), "pgid": os.getpgid(0), "sid": os.getsid(0), "tty": tty,
            "parent": parent, "parent_pgid": os.getpgid(parent), "parent_sid": os.getsid(parent),
            "hooks": os.environ.get("GROK_CLAUDE_HOOKS_ENABLED")}) + "\n")
    if os.environ.get("GROK_CLAUDE_HOOKS_ENABLED") != "0":
        settings = Path(os.environ["HOME"]) / ".claude/settings.json"
        if settings.exists():
            for group in json.loads(settings.read_text()).get("hooks", {}).get("SessionEnd", []):
                for hook in group["hooks"]:
                    subprocess.run(["sh", "-c", hook["command"]], stdin=subprocess.DEVNULL)
    # Only a group and a session this process leads: never a test runner's.
    if os.getpgid(0) == os.getpid():
        os.killpg(0, signal.SIGHUP)
    if os.getsid(0) == os.getpid():
        os.killpg(os.getsid(0), signal.SIGTERM)
