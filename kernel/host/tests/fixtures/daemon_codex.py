"""Daemon lifecycle scenarios using the existing, kernel-based Codex test protocol."""
import importlib.util
import json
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
source = Path(__file__).resolve().parents[4] / "kernel/engine-codex/tests/fake_app_server.py"
spec = importlib.util.spec_from_file_location("scripted_codex", source)
agent = importlib.util.module_from_spec(spec)
spec.loader.exec_module(agent)
# The signals this engine was started with blocked: the daemon hands its own mask down.
import signal
agent.log({"sigmask": sorted(int(s) for s in signal.pthread_sigmask(signal.SIG_BLOCK, []))})
original_turn = agent.run_turn
scenario = os.environ.get("FAKE_TURN")
if scenario == "hold_once":
    # Distinct ids per turn, and no turn accepted while an earlier request still waits.
    os.environ["FAKE_STRICT"] = "1"


def refuse_for_quota(thread, turn):
    """`FAKE_QUOTA_DIR/refuse` (JSON) makes this turn refused for a used-up window, once:
    `act` runs a cell first, `snapshot` (default true) sends the window's reset time two
    seconds ahead, `message` is the error's text."""
    plan = Path(os.environ["FAKE_QUOTA_DIR"]) / "refuse"
    if not plan.exists():
        return False
    settings = json.loads(plan.read_text() or "{}")
    plan.unlink()
    if settings.get("act"):
        # Codex lists its tools once per thread before the model runs; orcharness checks them.
        if agent.raw_events and not agent.tools_sent:
            agent.tools_sent = True
            agent.send({"method": "rawResponseItem/completed", "params": {
                "threadId": thread, "turnId": turn, "item": agent.tool_list()}})
        agent.ask("q-1", "item/tool/call", {"threadId": thread, "turnId": turn, "callId": "call-q",
                                           "tool": "run_code", "arguments": {"code": "print('agi')"}})
    if settings.get("snapshot", True):
        agent.send({"method": "account/rateLimits/updated", "params": {"rateLimits": {
            "limitId": "codex",
            "primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": int(time.time()) + 2},
            "secondary": {"usedPercent": 40, "windowDurationMins": 10080, "resetsAt": int(time.time()) + 600000}}}})
    error = {"message": settings.get("message", "You've hit your usage limit."),
             "codexErrorInfo": "usageLimitExceeded"}
    agent.send({"method": "turn/completed", "params": {"threadId": thread,
                "turn": {"id": turn, "status": "failed", "error": error, "items": []}}})
    return True


held = []


def run_turn(thread, turn, prompt):
    if scenario == "quota" and refuse_for_quota(thread, turn):
        return
    if os.environ.get("FAKE_PLAN_CASE") and Path(os.environ["FAKE_PLAN_CASE"]).exists():
        if "Make a plan for hello.txt" in prompt or "Continue planning and consider" in prompt:
            if agent.raw_events and not agent.tools_sent:
                agent.tools_sent = True
                agent.send({"method": "rawResponseItem/completed", "params": {
                    "threadId": thread, "turnId": turn, "item": agent.tool_list()}})
            # The mark may hold the rest of a long plan.
            plan = "Write bonjour to hello.txt." + Path(os.environ["FAKE_PLAN_CASE"]).read_text()
            agent.send({"method": "item/completed", "params": {
                "threadId": thread, "turnId": turn,
                "item": {"type": "plan", "id": "p1", "text": plan}}})
            agent.send({"method": "turn/completed", "params": {
                "threadId": thread, "turn": {"id": turn, "status": "completed", "items": []}}})
            return
    context = {"threadId": thread, "turnId": turn}
    if Path(os.environ.get("FAKE_ASK_CASE") or os.devnull).is_file() and prompt.rstrip().endswith("Ask me first"):
        # Blocks until the operator answers, or the daemon dies.
        agent.log({"question_answer": agent.ask("question-1", "item/tool/requestUserInput", {
            **context, "questions": [{
                "id": "base", "header": "Database", "question": "Which database?",
                "options": [{"label": label, "description": label} for label in ("SQLite", "Postgres")]}]})})
        agent.send({"method": "turn/completed", "params": {
            "threadId": thread, "turn": {"id": turn, "status": "completed", "items": []}}})
        return
    if scenario in ("hang_once", "structured"):
        # The scripted app-server's own: the first turn says nothing until interrupted.
        original_turn(thread, turn, prompt)
        return
    if Path(os.environ.get("FAKE_PROTECTED_CASE") or os.devnull).is_file():
        code = "orcharness.write_file('.env', 'MODE_TEST=1')"
    elif scenario == "wait":
        while not Path(os.environ["FAKE_RELEASE"]).exists():
            time.sleep(0.025)
        code = "print('Libéré.')"
    elif scenario == "hold" or (scenario == "hold_once" and not held):
        held.append(turn)
        code = "import os, time\nfrom pathlib import Path\nPath('kernel.pid').write_text(str(os.getpid()))\ntime.sleep(300)"
    elif scenario == "protected":
        code = "orcharness.write_file('.env', 'MODE_TEST=1')"
    else:
        code = "orcharness.write_file('hello.txt', 'bonjour\\n')\nprint(42)"
    os.environ["FAKE_TURN"] = "tool"
    os.environ["FAKE_CODE"] = code
    original_turn(thread, turn, prompt)


agent.run_turn = run_turn
sys.argv = [sys.argv[0]] + [argument for argument in sys.argv[1:] if not argument.startswith("FAKE_")]
agent.main()
