#!/usr/bin/env python3
import json
import os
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
catalog = Path(os.environ["GROK_HOME"]) / "models_cache.json"
catalog.write_text(json.dumps({"models": {"grok-fixture": {"info": {
    "id": "grok-fixture", "context_window": 256000, "context_windows": [256000, 500000]
}}}}))
print(json.dumps({"type": "system", "apiKeySource": "oauth", "tools": [],
                  "mcp_servers": [], "model": "grok-fixture"}))
print(json.dumps({"type": "result", "uuid": "second" if continued else "first",
    "usage": {"input_tokens": 7003 if continued else 1000, "output_tokens": 35},
    "structured_output": {
    "answer": "GROK_OK" if continued else "",
    "command": "" if continued else "printf 'GROK_OK\\n' > grok.txt",
    "description": "" if continued else "Write the witness",
}}))
