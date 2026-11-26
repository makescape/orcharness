"""Daemon lifecycle scenarios using the existing, kernel-based Codex test protocol."""
import importlib.util
import os
from pathlib import Path
import sys
import time

sys.dont_write_bytecode = True

for argument in sys.argv[1:]:
    key, separator, value = argument.partition("=")
    if separator:
        os.environ[key] = value
if "--version" in sys.argv:
    print("codex-cli " + os.environ["FAKE_VERSION"])
    raise SystemExit(0)
if os.environ.get("FAKE_PID"):
    Path(os.environ["FAKE_PID"]).write_text(str(os.getpid()))
os.environ.setdefault("FAKE_LOG", os.devnull)
os.environ["FAKE_SIGNED_IN"] = "1"
source = Path(__file__).resolve().parents[4] / "crates/codeharness-engine-codex/tests/fake_app_server.py"
spec = importlib.util.spec_from_file_location("scripted_codex", source)
agent = importlib.util.module_from_spec(spec)
spec.loader.exec_module(agent)
original_turn = agent.run_turn
scenario = os.environ.get("FAKE_TURN")


def run_turn(thread, turn, prompt):
    if scenario == "wait":
        while not Path(os.environ["FAKE_RELEASE"]).exists():
            time.sleep(0.025)
        code = "print('Libéré.')"
    elif scenario == "hold":
        code = "import os, time\nfrom pathlib import Path\nPath('kernel.pid').write_text(str(os.getpid()))\ntime.sleep(300)"
    else:
        code = "codeharness.write_file('hello.txt', 'bonjour\\n')\nprint(42)"
    os.environ["FAKE_TURN"] = "tool"
    os.environ["FAKE_CODE"] = code
    original_turn(thread, turn, prompt)


agent.run_turn = run_turn
sys.argv = [sys.argv[0]] + [argument for argument in sys.argv[1:] if not argument.startswith("FAKE_")]
agent.main()
