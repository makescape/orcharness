#!/usr/bin/env python3
import json
import sys
from pathlib import Path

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
prompt = Path(option("--prompt-file")).read_text()
continued = '"role":"bash"' in prompt
print(json.dumps({"type": "system", "apiKeySource": "oauth", "tools": [],
                  "mcp_servers": [], "model": "grok-fixture"}))
print(json.dumps({"type": "result", "structured_output": {
    "answer": "GROK_OK" if continued else "",
    "command": "" if continued else "printf 'GROK_OK\\n' > grok.txt",
    "description": "" if continued else "Write the witness",
}}))
