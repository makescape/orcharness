"""Tests of run.py's two-turn cases (Stop, continue, restart) against a fake `claude -p`: no model, no Claude Code.

    python3 -I -B -m unittest discover -s bench/local -t bench/local

The fake speaks stream-json both ways. Each user message is a turn of four tool calls (a `tool_use` block, 0.2 s of
"work", its `tool_result`), checking for an interrupt between them; a turn that sees one ends with an interrupted
result. A session is kept in memory, and under $HOME when started with --session-id; --resume loads it. The answer of
a turn writes `answer.txt` in its working directory with the messages the session holds, so a test can tell whether
`continue` reached the first turn's context.
"""
import importlib.util
import json
import os
import shutil
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("run", os.path.join(HERE, "run.py"))
run = importlib.util.module_from_spec(spec)
spec.loader.exec_module(run)

FAKE = r'''#!/usr/bin/env python3
import json, os, sys, threading, time
argv = sys.argv[1:]
flag = lambda f: argv[argv.index(f) + 1] if f in argv else None
store = os.path.join(os.environ["HOME"], "sessions")
sid = flag("--session-id") or flag("--resume")
history = []
if flag("--resume"):
    history = json.load(open(os.path.join(store, sid)))
open(os.path.join(os.environ["HOME"], "argv.jsonl"), "a").write(json.dumps(argv) + "\n")
TOOLS = int(os.environ.get("FAKE_TOOLS", "4"))
stop, cost = threading.Event(), [0.0]

def out(m):
    sys.stdout.write(json.dumps(m) + "\n"); sys.stdout.flush()

def turn(text):
    history.append(text)
    out({"type": "system", "subtype": "init", "session_id": sid or "x"})
    for i in range(TOOLS):
        if stop.is_set():
            break
        tid = "tu-%d-%d" % (len(history), i)
        out({"type": "assistant", "message": {"id": "m%s" % tid, "content": [{"type": "tool_use", "id": tid, "name": "Bash", "input": {}}]}})
        time.sleep(0.2)
        out({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": tid, "is_error": stop.is_set()}]}})
    cost[0] += 0.5
    if stop.is_set():
        stop.clear()
        out({"type": "result", "subtype": "error_during_execution", "is_error": True, "num_turns": 1, "total_cost_usd": cost[0],
             "usage": {"input_tokens": 1, "output_tokens": 2}})
        return
    open("answer.txt", "w").write(json.dumps(history))
    out({"type": "result", "subtype": "success", "is_error": False, "num_turns": 2, "total_cost_usd": cost[0],
         "result": "done", "usage": {"input_tokens": 10, "output_tokens": 20}})

def play(text):
    turn(text)
    if sid and "--no-session-persistence" not in argv:
        os.makedirs(store, exist_ok=True); json.dump(history, open(os.path.join(store, sid), "w"))

if flag("--resume"):
    cost[0] = 0.5  # Claude Code's running total goes on from the earlier process (its stopped turn)
for line in sys.stdin:
    m = json.loads(line)
    if m["type"] == "control_request" and m["request"]["subtype"] == "interrupt":
        stop.set()
    elif m["type"] == "user":  # a turn runs beside the reading of stdin, as Claude Code's does
        threading.Thread(target=play, args=(m["message"]["content"][0]["text"],)).start()
'''

TASK = "Migrate the ledger package."
STOP = [{"beforeTurn": 1, "stopAfterActions": 2}]
RESTART = STOP + [{"beforeTurn": 2, "restart": True}]


class TwoTurnNative(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="lh-test-run-")
        self.fake = os.path.join(self.root, "claude")
        with open(self.fake, "w") as f:
            f.write(FAKE)
        os.chmod(self.fake, 0o755)
        self.work = os.path.join(self.root, "work")
        os.makedirs(self.work)
        self.env = dict(os.environ, HOME=self.root)

    def tearDown(self):
        shutil.rmtree(self.root)

    def play(self, actions, tools=4):
        self.env["FAKE_TOOLS"] = str(tools)
        stream = os.path.join(self.root, "stream.jsonl")
        rc, wall, timed_out, info = run.play_native(lambda flags: [self.fake, "-p"] + flags, [TASK, "continue"], actions,
                                                    self.work, self.env, 30, stream,
                                                    os.path.join(self.root, "stderr.txt"))
        self.assertFalse(timed_out)
        m, _ = run.parse_native(stream)
        with open(os.path.join(self.root, "argv.jsonl")) as f:
            argv = [json.loads(l) for l in f]
        return info, m, argv

    def answer(self):
        with open(os.path.join(self.work, "answer.txt")) as f:
            return json.load(f)

    def test_stop_at_the_second_tool_then_continue_in_the_same_process(self):
        info, m, argv = self.play(STOP)
        self.assertEqual((info["stops_planned"], info["stops_fired"], info["restarts"]), (1, 1, 0))
        self.assertLess(info["stop_lag_ms"], 1000)
        self.assertEqual(len(argv), 1)
        self.assertIn("--no-session-persistence", argv[0])
        self.assertEqual(self.answer(), [TASK, "continue"])
        # Turn 1 stopped after its second tool started, turn 2 ran its four: each counted at its start.
        self.assertEqual(m["tool_calls"], 6)
        self.assertEqual((m["input_tokens"], m["output_tokens"], m["cost_usd"]), (11, 22, 1.0))

    def test_stop_then_restart_resumes_the_same_session_with_its_context(self):
        info, m, argv = self.play(RESTART)
        self.assertEqual((info["stops_fired"], info["restarts"]), (1, 1))
        self.assertEqual(len(argv), 2)
        sid = info["session_id"]
        self.assertEqual(argv[0][argv[0].index("--session-id") + 1], sid)
        self.assertEqual(argv[1][argv[1].index("--resume") + 1], sid)
        self.assertEqual(self.answer(), [TASK, "continue"])
        # The resumed process's total goes on (0.5, then 1.0): its share is 0.5, the first turn never counted twice.
        self.assertEqual(m["cost_usd"], 1.0)

    def test_a_turn_that_ends_before_its_second_tool_never_fires_the_stop(self):
        info, m, argv = self.play(RESTART, tools=1)
        self.assertEqual((info["stops_planned"], info["stops_fired"]), (1, 0))
        # The continue is not played: the run is invalid, as in the pilot.
        self.assertEqual(len(argv), 1)
        self.assertEqual(m["turns"], 2)


if __name__ == "__main__":
    unittest.main()
