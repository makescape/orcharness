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


class ResumedTokens(unittest.TestCase):
    def test_a_resumed_process_counts_only_the_tokens_it_adds(self):
        # Claude Code reports the session's running totals: the second process repeats the first one's tokens.
        root = tempfile.mkdtemp(prefix="lh-test-run-")
        try:
            out = os.path.join(root, "stdout.txt")
            first = {"input_tokens": 4, "output_tokens": 1900, "cache_read_tokens": 2400, "cache_write_tokens": 2000, "turns": 2, "tool_calls": 2}
            second = {"input_tokens": 14, "output_tokens": 2700, "cache_read_tokens": 20800, "cache_write_tokens": 5000, "turns": 4, "tool_calls": 3}
            with open(out, "w") as f:
                f.write(json.dumps(first) + "\n" + json.dumps(second) + "\n")
            m = run.parse_lean(out, [])
            self.assertEqual((m["input_tokens"], m["output_tokens"], m["cache_read_tokens"], m["cache_write_tokens"]), (14, 2700, 20800, 5000))
            self.assertEqual((m["turns"], m["tool_calls"]), (6, 5))  # leanharness's own counts, per process
        finally:
            shutil.rmtree(root)


if __name__ == "__main__":
    unittest.main()


REPO = os.path.dirname(os.path.dirname(HERE))
LEAN = os.path.join(REPO, "target", "debug", "leanharness")


@unittest.skipUnless(os.path.exists(LEAN), "cargo build first (target/debug/leanharness)")
class TwoTurnLean(unittest.TestCase):
    """The real debug leanharness, its bash in bwrap, with tests/fake_claude.py as `claude`."""

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="lh-test-run-")
        self.fake = os.path.join(self.root, "fake")
        self.work = os.path.join(self.root, "work")
        self.rd = os.path.join(self.root, "run")
        for d in (self.fake, self.work, self.rd, os.path.join(self.root, "home")):
            os.makedirs(d)
        shutil.copy(os.path.join(REPO, "tests", "fake_claude.py"), os.path.join(self.fake, "claude"))
        self.env = dict(os.environ, HOME=os.path.join(self.root, "home"), LEANHARNESS_CLAUDE=os.path.join(self.fake, "claude"))
        for k in ("CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"):
            self.env.pop(k, None)

    def tearDown(self):
        shutil.rmtree(self.root)

    def play(self, actions, steps):
        with open(os.path.join(self.fake, "script.json"), "w") as f:
            json.dump({"steps": steps, "steps2": [{"command": "echo resumed > resumed.txt"}, {"text": "Done."}]}, f)
        cmd = lambda text, journal, extra: [LEAN, "run", "--task", text, "--workdir", self.work, "--journal", journal] + extra
        stop = os.path.join(self.root, "stop")
        rc, wall, timed_out, info, journals = run.play_lean(cmd, [TASK, "continue"], actions, self.work, self.env, 60,
                                                             self.rd, stop)
        self.assertFalse(timed_out)
        self.assertFalse(os.path.exists(stop))
        with open(os.path.join(self.fake, "log.jsonl")) as f:
            log = [json.loads(l) for l in f]
        m = run.parse_lean(os.path.join(self.rd, "stdout.txt"), journals)
        return info, m, log

    STEPS = [{"command": "echo a > a.txt"}, {"command": "sleep 20 && touch late"}, {"wait_interrupt": True},
             {"text": "not reached"}]

    def test_stop_at_the_second_tool_then_continue_in_the_same_process(self):
        info, m, log = self.play(STOP, self.STEPS)
        self.assertEqual((info["stops_fired"], info["late_stops"], info["restarts"]), (1, 0, 0))
        self.assertIsNotNone(info["stop_lag_ms"])
        self.assertFalse(os.path.exists(os.path.join(self.work, "late")))  # the running command was stopped
        self.assertTrue(os.path.exists(os.path.join(self.work, "resumed.txt")))
        self.assertEqual([l["prompt"] for l in log if "prompt" in l][1], "continue")
        self.assertEqual(len([l for l in log if "argv" in l]), 1)
        self.assertEqual((m["stop"], m["tool_calls"]), ("end_turn", 3))

    def test_stop_then_restart_resumes_the_same_session_in_a_new_process(self):
        info, m, log = self.play(RESTART, self.STEPS)
        self.assertEqual((info["stops_fired"], info["restarts"]), (1, 1))
        argv = [l["argv"] for l in log if "argv" in l]
        sid = argv[0][argv[0].index("--session-id") + 1]
        self.assertEqual(argv[1][argv[1].index("--resume") + 1], sid)
        self.assertTrue([l["prompt"] for l in log if "prompt" in l][1].endswith("continue"))
        self.assertTrue(os.path.exists(os.path.join(self.work, "resumed.txt")))
        self.assertEqual(m["tool_calls"], 3)  # summed over both processes

    def test_a_turn_that_ends_before_its_second_tool_never_fires_the_stop(self):
        info, m, log = self.play(RESTART, [{"command": "echo a > a.txt"}, {"text": "Done."}])
        self.assertEqual((info["stops_planned"], info["stops_fired"]), (1, 0))
        self.assertEqual(len([l for l in log if "argv" in l]), 1)
